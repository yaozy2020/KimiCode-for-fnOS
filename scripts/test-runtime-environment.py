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
