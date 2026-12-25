import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('runtime', ROOT / 'cmd/runtime-environment.py')
runtime = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runtime)


class RuntimeTest(unittest.TestCase):
    def test_probe_never_returns_arbitrary_output(self):
        spec = ('test', 'Test', ('test-tool',), ('--version',))
        with tempfile.TemporaryDirectory() as folder:
            program = Path(folder) / 'test-tool'
            program.write_text(''); program.chmod(0o700)
            with patch.object(runtime.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, b'3.12.4 secret-sentinel')):
                item = runtime.probe_tool(spec, {'PATH': folder})
            self.assertEqual(item['version'], '3.12.4')
            self.assertNotIn('secret-sentinel', str(item))

    def test_multivolume_numeric_versions_and_registered_aliases(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()

            def suite(volume, name, program):
                path = root / volume / '@appcenter' / name
                (path / 'bin').mkdir(parents=True)
                (path / 'lib').mkdir()
                if program:
                    (path / 'bin' / program).touch(mode=0o755)
                return path

            node = suite('vol2', 'nodejs_v24', 'node')
            python = suite('vol1', 'python312', 'python3')
            for path in (node, python):
                alias = root / 'var/apps' / path.name / 'target'
                alias.parent.mkdir(parents=True)
                alias.symlink_to(path)
            old = suite('vol9', 'nodejs_v9', 'node')
            suite('vol9', 'nodejs_v22', 'node')
            suite('vol9', 'python39', 'python3')
            suite('vol9', 'nodejs_v25', None)
            duplicate = suite('vol1', 'nodejs_v24', 'node')
            unknown = suite('vol2', 'python312-extra', 'python3')
            (node.parent / 'python399').symlink_to(unknown)
            roots = runtime.package_roots(root)
            self.assertEqual(roots.count(node), 1)
            self.assertIn(old, roots)
            self.assertNotIn(duplicate, roots)
            self.assertNotIn(unknown, roots)
            self.assertEqual(runtime.package_bins(roots), [python / 'bin', node / 'bin'])
            path, libs = runtime.runtime_paths(roots)
            for value, subdir in [(path, 'bin'), (libs, 'lib')]:
                folders = [Path(p) for p in value.split(os.pathsep)]
                self.assertEqual(len(folders), len({p.resolve() for p in folders}))
                self.assertEqual([p for p in folders if root in p.parents], [python / subdir, node / subdir])
            self.assertLess(libs.split(os.pathsep).index('/lib'), libs.split(os.pathsep).index(str(python / 'lib')))

    def test_no_suites_keeps_system_defaults(self):
        path, libs = runtime.runtime_paths([])
        self.assertEqual(libs, '')
        self.assertIn('/usr/bin', path.split(os.pathsep))
        self.assertNotIn('', path.split(os.pathsep))

    def test_sandbox_overall_budget_is_45s_and_tool_budget_stays_5s(self):
        self.assertEqual(runtime.SANDBOX_PROBE_TIMEOUT, 45)
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder).resolve()
            parent = base / 'engines'
            parent.mkdir(mode=0o700)
            sandbox = base / 'sandbox'
            sandbox.write_text(''); sandbox.chmod(0o700)
            timeouts = []

            def fake_run(command, **kwargs):
                self.assertEqual(command[:2], [str(sandbox), '--project'])
                self.assertEqual(command[3:6], ['--', '/usr/bin/python3', '-I'])
                self.assertEqual(command[-1], '--probe')
                self.assertNotIn('--tmp-root', command)
                self.assertEqual(kwargs['env']['PATH'], '/usr/bin:/bin')
                self.assertEqual(kwargs['env']['KIMI_CODE_CACHE_DIR'], command[2])
                timeouts.append(kwargs['timeout'])
                return subprocess.CompletedProcess(command, 0, stdout=b'[]', stderr=b'')

            with patch.object(runtime, 'probe', return_value=[{'id': 'host'}]), \
                    patch.object(runtime.subprocess, 'run', side_effect=fake_run):
                result = runtime.report(str(sandbox), str(parent))
            self.assertEqual(result, {'host': [{'id': 'host'}], 'sandbox': [],
                                      'sandbox_status': 'verified', 'sandbox_reason': None})
            self.assertEqual(timeouts, [45])
            self.assertEqual(list(parent.iterdir()), [])

            tool_file = base / 'tool'
            tool_file.write_text('')
            tool_file.chmod(0o755)
            probe_kwargs = []

            def fake_tool_run(command, **kwargs):
                probe_kwargs.append(kwargs['timeout'])
                return subprocess.CompletedProcess(command, 0, b'1.2.3')

            with patch.object(runtime.subprocess, 'run', side_effect=fake_tool_run):
                item = runtime.probe_tool(('tool', 'Tool', ('tool',), ('--version',)), {'PATH': str(base)})
            self.assertTrue(item['available'])
            self.assertEqual(probe_kwargs, [5])

    def test_report_sandbox_failures_are_contained_and_cleaned_up(self):
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder).resolve()
            parent = base / 'engines'
            parent.mkdir(mode=0o700)
            sandbox = base / 'sandbox'
            sandbox.write_text(''); sandbox.chmod(0o700)
            secret_path = str(base / 'private-sandbox-launcher')

            with patch.object(runtime, 'probe', return_value=[{'id': 'host'}]), \
                    patch.object(runtime.subprocess, 'run') as run:
                unavailable = runtime.report(None, str(parent))
                unavailable_missing = runtime.report(str(base / 'missing-sandbox'), str(parent))
                run.assert_not_called()
            for item in (unavailable, unavailable_missing):
                self.assertEqual(item, {'host': [{'id': 'host'}], 'sandbox': None,
                                        'sandbox_status': 'unavailable', 'sandbox_reason': None})

            outcomes = [
                (subprocess.TimeoutExpired(cmd=secret_path, timeout=45), 'timeout'),
                (OSError(f'spawn failed at {secret_path}'), 'spawn_failed'),
                (PermissionError(f'denied {secret_path}'), 'spawn_failed'),
                (subprocess.SubprocessError(f'pipe error {secret_path}'), 'spawn_failed'),
                (subprocess.CompletedProcess([], 1, stdout=b'[]', stderr=secret_path.encode()), 'exit_nonzero'),
                (subprocess.CompletedProcess([], -9, stdout=b'', stderr=b'killed'), 'exit_nonzero'),
                (subprocess.CompletedProcess([], 0, stdout=b'not-json', stderr=b''), 'invalid_output'),
                (subprocess.CompletedProcess([], 0, stdout=b'\xff', stderr=b''), 'invalid_output'),
                (subprocess.CompletedProcess([], 0, stdout=b'null', stderr=b''), 'invalid_output'),
                (subprocess.CompletedProcess([], 0, stdout=b'{"ok": true}', stderr=b''), 'invalid_output'),
            ]
            labels = {label for _, label in outcomes}
            self.assertEqual(labels, {'timeout', 'spawn_failed', 'exit_nonzero', 'invalid_output'})
            for outcome, expected_reason in outcomes:
                with self.subTest(reason=expected_reason, outcome=outcome), \
                        patch.object(runtime, 'probe', return_value=[{'id': 'host'}]), \
                        patch.object(runtime.subprocess, 'run',
                                     side_effect=outcome if isinstance(outcome, BaseException) else None,
                                     return_value=None if isinstance(outcome, BaseException) else outcome) as run:
                    result = runtime.report(str(sandbox), str(parent))
                    self.assertEqual(run.call_args.kwargs['timeout'], 45)
                    self.assertEqual(result['sandbox_status'], 'probe_failed')
                    self.assertEqual(result['sandbox_reason'], expected_reason)
                    self.assertIsNone(result['sandbox'])
                    self.assertEqual(result['host'], [{'id': 'host'}])
                    self.assertNotIn(secret_path, json.dumps(result))
                    self.assertNotIn(str(sandbox), json.dumps(result))
                    self.assertEqual(list(parent.iterdir()), [])

    def test_sandbox_paths_and_system_openssl_match_host(self):
        with tempfile.TemporaryDirectory(prefix='.runtime-test-', dir=ROOT) as folder:
            env = {'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': folder}
            command = ['/usr/bin/python3', '-IBc',
                       'import json, os, ssl; print(json.dumps([os.environ["PATH"], '
                       'os.getenv("LD_LIBRARY_PATH", ""), ssl.OPENSSL_VERSION]))']
            host = json.loads(subprocess.check_output(command, env=env, timeout=5))
            # Use the same /usr/bin/env wrapper as local stdio MCP commands.
            result = json.loads(subprocess.check_output(
                [ROOT / 'cmd/kimi-code-sandbox', '--project', folder, '--', '/usr/bin/env', *command],
                env=env, timeout=20))
            self.assertEqual(result[:2], list(runtime.runtime_paths()))
            self.assertEqual(result[2], host[2])

    def test_runtime_suite_readonly_and_project_tools(self):
        with tempfile.TemporaryDirectory(prefix='.runtime-test-', dir=ROOT) as folder:
            result = runtime.report(str(ROOT / 'cmd/kimi-code-sandbox'), folder)
            self.assertEqual(result['sandbox_status'], 'verified')
            for name in ['python', 'git', 'shell']:
                self.assertTrue(next(item for item in result['sandbox'] if item['id'] == name)['available'])
            for key, command in [('node', 'node'), ('python', 'python3')]:
                host = next(item for item in result['host'] if item['id'] == key)
                sandbox = next(item for item in result['sandbox'] if item['id'] == key)
                self.assertEqual(sandbox, host)
                for folder in runtime.package_bins():
                    if os.access(folder / command, os.X_OK):
                        self.assertEqual(sandbox['path'], str((folder / command).resolve()))
                        break


if __name__ == '__main__':
    unittest.main()
