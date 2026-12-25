import importlib.util
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch

ROOT = Path(__file__).resolve().parents[1]
SANDBOX = ROOT / 'cmd/kimi-code-sandbox'
spec = importlib.util.spec_from_file_location('runtime', ROOT / 'cmd/runtime-environment.py')
runtime = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runtime)


def overlaps(left, right):
    return left == right or left in right.parents or right in left.parents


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

    def test_gh_probe_available_uses_version_flag_only(self):
        gh_spec = next(spec for spec in runtime.TOOLS if spec[0] == 'gh')
        self.assertEqual(gh_spec, ('gh', 'GitHub CLI', ('gh',), ('--version',)))
        with tempfile.TemporaryDirectory() as folder:
            program = Path(folder) / 'gh'
            program.write_text(''); program.chmod(0o700)
            calls = []

            def fake_run(command, **kwargs):
                calls.append((command, kwargs))
                return subprocess.CompletedProcess(
                    command, 0,
                    b'gh version 2.23.0 (2023-02-27 Debian 2.23.0+dfsg1-1)\n'
                    b'https://github.com/cli/cli/releases/tag/v2.23.0\n')

            env = {'PATH': folder, 'HOME': folder, 'TMPDIR': folder}
            with patch.object(runtime.subprocess, 'run', side_effect=fake_run):
                item = runtime.probe_tool(gh_spec, env)
            self.assertEqual(item, {'id': 'gh', 'name': 'GitHub CLI', 'available': True,
                                    'path': str(program), 'version': '2.23.0', 'reason': None})
            self.assertEqual(len(calls), 1)
            command, kwargs = calls[0]
            self.assertEqual([str(part) for part in command], [str(program), '--version'])
            self.assertEqual(kwargs['env'], env)
            self.assertFalse({'GH_TOKEN', 'GITHUB_TOKEN', 'GH_CONFIG_DIR'} & set(kwargs['env']))

    def test_gh_probe_missing_and_probe_failed(self):
        gh_spec = next(spec for spec in runtime.TOOLS if spec[0] == 'gh')
        with tempfile.TemporaryDirectory() as folder:
            item = runtime.probe_tool(gh_spec, {'PATH': folder})
            self.assertEqual(item, {'id': 'gh', 'name': 'GitHub CLI', 'available': False,
                                    'path': None, 'version': None, 'reason': 'missing'})
            program = Path(folder) / 'gh'
            program.write_text(''); program.chmod(0o700)
            for result in (subprocess.CompletedProcess([], 1, b'gh version 2.23.0'),
                           subprocess.CompletedProcess([], 0, b'no version here')):
                with patch.object(runtime.subprocess, 'run', return_value=result):
                    failed = runtime.probe_tool(gh_spec, {'PATH': folder})
                self.assertEqual(failed['available'], False)
                self.assertIsNone(failed['version'])
                self.assertEqual(failed['reason'], 'probe_failed')

    def test_host_gh_version_detected_offline(self):
        items = runtime.probe(paths=('/usr/bin:/bin', ''))
        gh_item = next(item for item in items if item['id'] == 'gh')
        self.assertEqual(gh_item['name'], 'GitHub CLI')
        if not any((root / 'gh').is_file() for root in runtime.SYSTEM_BINS):
            self.assertFalse(gh_item['available'])
            self.assertEqual(gh_item['reason'], 'missing')
            return
        self.assertTrue(gh_item['available'], gh_item)
        self.assertRegex(gh_item['version'], r'^\d+\.\d+\.\d+$')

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
            mounted = runtime.sandbox_mount_roots(roots)
            self.assertIn(old, mounted)
            self.assertIn(node, mounted)
            self.assertIn(python, mounted)
            self.assertNotIn(node.parent / 'nodejs_v25', mounted)
            path, libs = runtime.runtime_paths(roots)
            for value, subdir in [(path, 'bin'), (libs, 'lib')]:
                folders = [Path(p) for p in value.split(os.pathsep)]
                self.assertEqual(len(folders), len({p.resolve() for p in folders}))
                self.assertEqual([p for p in folders if root in p.parents], [python / subdir, node / subdir])
            self.assertLess(libs.split(os.pathsep).index('/lib'), libs.split(os.pathsep).index(str(python / 'lib')))

    def test_mount_roots_reject_missing_tools_and_cross_links(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()

            def suite(volume, name):
                path = root / volume / '@appcenter' / name
                (path / 'bin').mkdir(parents=True)
                (path / 'lib').mkdir()
                return path

            def program(path, name, mode=0o755):
                target = path / 'bin' / name
                target.write_text('#!/bin/sh\n')
                target.chmod(mode)
                return target

            node24 = suite('vol2', 'nodejs_v24')
            program(node24, 'node')
            node22 = suite('vol3', 'nodejs_v22')
            program(node22, 'node')
            empty_node = suite('vol4', 'nodejs_v25')
            git = suite('vol3', 'git')
            program(git, 'git')
            no_exec_py = suite('vol4', 'python39')
            program(no_exec_py, 'python3', mode=0o644)
            cross_exec = suite('vol4', 'php82')
            (cross_exec / 'bin' / 'php').symlink_to(node24 / 'bin' / 'node')
            cross_bin = root / 'vol4/@appcenter/python311'
            cross_bin.symlink_to(node24, target_is_directory=True)
            # A differently named suite alias pointing at node24 must not be
            # treated as a separate or trusted suite root.
            (root / 'var/apps/git').mkdir(parents=True)
            (root / 'var/apps/git/target').symlink_to(node24)
            (root / 'var/apps/python399').mkdir(parents=True)
            (root / 'var/apps/python399/target').symlink_to(node24)

            roots = runtime.package_roots(root)
            self.assertEqual(roots.count(node24), 1)
            self.assertNotIn(cross_bin, roots)
            mounted = runtime.sandbox_mount_roots(roots)
            self.assertIn(node22, mounted)
            self.assertIn(node24, mounted)
            self.assertIn(git, mounted)
            for rejected in (empty_node, no_exec_py, cross_exec, cross_bin):
                self.assertNotIn(rejected, mounted)
            bins = runtime.package_bins(roots)
            self.assertEqual(bins, [node24 / 'bin'])
            path, libs = runtime.runtime_paths(roots)
            self.assertNotIn(str(git / 'bin'), path.split(os.pathsep))
            self.assertNotIn(str(git / 'lib'), libs.split(os.pathsep))
            self.assertNotIn(str(empty_node / 'lib'), libs.split(os.pathsep))

    def test_sandbox_paths_cli_outputs_canonical_mounts(self):
        output = subprocess.check_output(
            ['/usr/bin/python3', '-IB', str(ROOT / 'cmd/runtime-environment.py'), '--sandbox-paths'],
            env={'PATH': '/usr/bin:/bin'}, timeout=10, text=True)
        lines = output.split('\n')
        self.assertTrue(lines[-1] == '')
        lines = lines[:-1]
        self.assertGreaterEqual(len(lines), 2)
        self.assertIn('/usr/bin', lines[0].split(os.pathsep))
        mounts = [Path(line) for line in lines[2:]]
        self.assertEqual(len(mounts), len(set(mounts)))
        for mount in mounts:
            self.assertTrue(mount.is_dir(), mount)
            self.assertEqual(str(mount.resolve()), str(mount))
            self.assertRegex(str(mount), r'/vol[1-9][0-9]*/@appcenter/[^/]+$')

    def test_no_suites_keeps_system_defaults(self):
        path, libs = runtime.runtime_paths([])
        self.assertEqual(libs, '')
        self.assertIn('/usr/bin', path.split(os.pathsep))
        self.assertNotIn('', path.split(os.pathsep))

    def test_sandbox_probe_cli_uses_given_home_and_tmpdir(self):
        with tempfile.TemporaryDirectory() as folder:
            base = Path(folder).resolve()
            home = base / 'given-home'
            tmpdir = base / 'given-tmp'
            bindir = base / 'bin'
            for directory in (home, tmpdir, bindir):
                directory.mkdir()
            record = base / 'seen.txt'
            for program in ('node', 'npm', 'python3', 'pip3', 'git', 'gh', 'bash', 'sh', 'go', 'rustc', 'java', 'php'):
                script = bindir / program
                script.write_text(f'#!/bin/sh\nprintf "%s|%s\\n" "$HOME" "$TMPDIR" >> "{record}"\necho 7.8.9\n')
                script.chmod(0o755)
            result = subprocess.run(
                ['/usr/bin/python3', '-I', '-B', str(ROOT / 'cmd/runtime-environment.py'), '--probe'],
                env={'PATH': str(bindir), 'LD_LIBRARY_PATH': '', 'HOME': str(home), 'TMPDIR': str(tmpdir)},
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=15, check=True)
            items = json.loads(result.stdout)
            self.assertTrue(all(item['available'] and item['version'] == '7.8.9' for item in items))
            rows = record.read_text().splitlines()
            self.assertGreater(len(rows), 5)
            self.assertEqual(set(rows), {f'{home}|{tmpdir}'})

    def test_report_uses_private_tmp_root_and_non_overlapping_project(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            base = Path(folder).resolve()
            tmp_root = base / 'sandbox-tmp'
            parent = base / 'engines'
            tmp_root.mkdir(mode=0o700)
            parent.mkdir(mode=0o700)
            sandbox = base / 'sandbox'
            sandbox.write_text(''); sandbox.chmod(0o700)
            seen = {}

            def fake_probe(paths=None, home=None, tmpdir=None):
                home_path, tmp_path = Path(home), Path(tmpdir)
                self.assertTrue(home_path.is_dir() and tmp_path.is_dir())
                self.assertTrue(overlaps(home_path, tmp_root.resolve()))
                self.assertTrue(overlaps(tmp_path, tmp_root.resolve()))
                self.assertNotEqual(home_path, tmp_path)
                self.assertEqual(stat.S_IMODE(home_path.stat().st_mode), 0o700)
                self.assertEqual(stat.S_IMODE(tmp_path.stat().st_mode), 0o700)
                seen['host_dirs'] = (home_path, tmp_path)
                return [{'id': 'host-ok'}]

            def fake_run(command, **kwargs):
                self.assertEqual(command[:4], [str(sandbox), '--tmp-root', str(tmp_root), '--project'])
                project = Path(command[4]).resolve()
                self.assertTrue(project.is_dir())
                self.assertEqual(project.parent, parent)
                self.assertFalse(overlaps(project, tmp_root.resolve()))
                self.assertEqual(command[5:8], ['--', '/usr/bin/python3', '-I'])
                self.assertEqual(command[-1], '--probe')
                env = kwargs['env']
                self.assertEqual(Path(env['TMPDIR']).resolve(), tmp_root.resolve())
                self.assertNotIn('KIMI_CODE_CACHE_DIR', env)
                self.assertEqual(kwargs['timeout'], 45)
                seen['project'] = project
                return subprocess.CompletedProcess(command, 0, stdout=b'[{"id": "sandbox-ok"}]', stderr=b'')

            with patch.dict(os.environ, {'KIMICODE_SANDBOX_TMP': str(tmp_root)}), \
                    patch.object(runtime, 'probe', side_effect=fake_probe), \
                    patch.object(runtime.subprocess, 'run', side_effect=fake_run):
                result = runtime.report(str(sandbox), str(parent))
            self.assertEqual(result, {'host': [{'id': 'host-ok'}],
                                      'sandbox': [{'id': 'sandbox-ok'}],
                                      'sandbox_status': 'verified',
                                      'sandbox_reason': None})
            self.assertFalse(seen['project'].exists())
            for path in seen['host_dirs']:
                self.assertFalse(path.exists())
            self.assertEqual(list(tmp_root.iterdir()), [])

    def test_report_refuses_missing_or_overlapping_tmp_root(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            base = Path(folder).resolve()
            tmp_root = base / 'sandbox-tmp'
            parent = base / 'engines'
            tmp_root.mkdir(mode=0o700)
            parent.mkdir(mode=0o700)
            sandbox = base / 'sandbox'
            sandbox.write_text(''); sandbox.chmod(0o700)

            for env, probe_parent in (
                ({}, parent),
                ({'KIMICODE_SANDBOX_TMP': str(base / 'missing')}, parent),
                ({'KIMICODE_SANDBOX_TMP': str(tmp_root)}, tmp_root),
                ({'KIMICODE_SANDBOX_TMP': str(tmp_root)}, tmp_root / 'child'),
            ):
                with self.subTest(env=env, parent=probe_parent), \
                        patch.dict(os.environ, env, clear=True), \
                        patch.object(runtime, 'probe', return_value=[{'id': 'host'}]) as host_probe, \
                        patch.object(runtime.subprocess, 'run') as run:
                    result = runtime.report(str(sandbox), str(probe_parent))
                    run.assert_not_called()
                    self.assertEqual(result, {'host': [{'id': 'host'}], 'sandbox': None,
                                              'sandbox_status': 'unavailable',
                                              'sandbox_reason': None})
                    self.assertTrue(host_probe.called)
            self.assertEqual(list(tmp_root.iterdir()), [])

    def test_sandbox_overall_budget_is_45s_and_tool_budget_stays_5s(self):
        self.assertEqual(runtime.SANDBOX_PROBE_TIMEOUT, 45)
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            base = Path(folder).resolve()
            tmp_root = base / 'sandbox-tmp'
            parent = base / 'engines'
            tmp_root.mkdir(mode=0o700)
            parent.mkdir(mode=0o700)
            sandbox = base / 'sandbox'
            sandbox.write_text(''); sandbox.chmod(0o700)
            timeouts = []

            def fake_run(command, **kwargs):
                timeouts.append(kwargs['timeout'])
                return subprocess.CompletedProcess(command, 0, stdout=b'[]', stderr=b'')

            with patch.dict(os.environ, {'KIMICODE_SANDBOX_TMP': str(tmp_root)}), \
                    patch.object(runtime, 'probe', return_value=[{'id': 'host'}]), \
                    patch.object(runtime.subprocess, 'run', side_effect=fake_run):
                result = runtime.report(str(sandbox), str(parent))
            self.assertEqual(timeouts, [45])
            self.assertEqual(result['sandbox_status'], 'verified')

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
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            base = Path(folder).resolve()
            tmp_root = base / 'sandbox-tmp'
            parent = base / 'engines'
            tmp_root.mkdir(mode=0o700)
            parent.mkdir(mode=0o700)
            sandbox = base / 'sandbox'
            sandbox.write_text(''); sandbox.chmod(0o700)
            secret_path = str(base / 'private-sandbox-launcher')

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
                        patch.dict(os.environ, {'KIMICODE_SANDBOX_TMP': str(tmp_root)}), \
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
                    self.assertEqual(list(tmp_root.iterdir()), [])

    def test_sandbox_paths_and_system_openssl_match_host(self):
        with tempfile.TemporaryDirectory(prefix='.runtime-test-', dir=ROOT) as folder:
            base = Path(folder).resolve()
            tmp_root = base / 'sandbox-tmp'
            project = base / 'project'
            tmp_root.mkdir(mode=0o700)
            tmp_root.chmod(0o700)
            project.mkdir()
            env = {'PATH': '/usr/bin:/bin'}
            command = ['/usr/bin/python3', '-IBc',
                       'import json, os, ssl; print(json.dumps([os.environ["PATH"], '
                       'os.getenv("LD_LIBRARY_PATH", ""), ssl.OPENSSL_VERSION]))']
            host = json.loads(subprocess.check_output(command, env=env, timeout=5))
            # Use the same /usr/bin/env wrapper as local stdio MCP commands.
            result = json.loads(subprocess.check_output(
                [SANDBOX, '--tmp-root', str(tmp_root), '--project', str(project),
                 '--', '/usr/bin/env', *command],
                env=env, timeout=20))
            self.assertEqual(result[0], runtime.runtime_paths()[0] + os.pathsep + '/opt/kimicode/bin')
            self.assertEqual(result[1], runtime.runtime_paths()[1])
            self.assertEqual(result[2], host[2])

    def test_runtime_suite_readonly_and_project_tools(self):
        with tempfile.TemporaryDirectory(prefix='.runtime-test-', dir=ROOT) as folder:
            base = Path(folder).resolve()
            project = base / 'project'
            tmp_root = base / 'sandbox-tmp'
            project.mkdir()
            tmp_root.mkdir(mode=0o700)
            tmp_root.chmod(0o700)
            with patch.dict(os.environ, {'KIMICODE_SANDBOX_TMP': str(tmp_root)}):
                result = runtime.report(str(SANDBOX), str(project))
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
            self.assertEqual(list(project.iterdir()), [])
            self.assertEqual(list(tmp_root.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
