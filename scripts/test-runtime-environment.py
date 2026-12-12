import importlib.util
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
            with patch.object(runtime.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, b'3.12.4 secret-sentinel')), patch.object(runtime.shutil, 'which', return_value=None):
                item = runtime.probe_tool(spec, [Path(folder)])
            self.assertEqual(item['version'], '3.12.4')
            self.assertNotIn('secret-sentinel', str(item))

    def test_runtime_suite_readonly_and_project_tools(self):
        with tempfile.TemporaryDirectory(prefix='.runtime-test-', dir=ROOT) as folder:
            result = runtime.report(str(ROOT / 'cmd/kimi-code-sandbox'), folder)
            self.assertEqual(result['sandbox_status'], 'verified')
            for name in ['python', 'git', 'shell']:
                self.assertTrue(next(item for item in result['sandbox'] if item['id'] == name)['available'])
            if any(Path('/').glob('vol*/@appcenter/python312/bin/python3')):
                self.assertTrue(next(item for item in result['sandbox'] if item['id'] == 'python')['version'].startswith('3.12.'))


if __name__ == '__main__':
    unittest.main()
