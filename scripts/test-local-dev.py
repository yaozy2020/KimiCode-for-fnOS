import subprocess
import tempfile
import unittest
from pathlib import Path


FLOW = Path(__file__).resolve().parents[1] / '.agents/skills/local-dev/task.sh'


class LocalFlowTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix='local dev ')
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name)
        subprocess.run(['git', 'init', '-q', self.repo], check=True)

    def flow(self, *args, check=True):
        return subprocess.run(['bash', FLOW, *args], cwd=self.repo, text=True,
                              capture_output=True, check=check)

    def test_new_tasks_are_independent_and_ignored(self):
        first = Path(self.flow('start', '刷新页面', '恢复同一会话').stdout.strip())
        second = Path(self.flow('start', '刷新页面', '另一个验收条件').stdout.strip())
        self.assertNotEqual(first, second)
        self.assertIn('恢复同一会话', first.read_text())
        subprocess.run(['git', 'check-ignore', '-q', first], cwd=self.repo, check=True)

    def test_check_preserves_failure_and_success_on_retry(self):
        record = Path(self.flow('start', '检查结果', '保留每次结果').stdout.strip())
        failure = self.flow('check', record, 'exit', '23', check=False)
        self.assertEqual(failure.returncode, 23)
        before_retry = record.read_text()
        self.assertIn('退出码 23', before_retry)
        (self.repo / '含 空格.txt').touch()
        self.flow('check', record, 'test', '-f', '含 空格.txt')
        self.assertTrue(record.read_text().startswith(before_retry))
        self.assertIn('退出码 0', record.read_text()[len(before_retry):])


if __name__ == '__main__':
    unittest.main()
