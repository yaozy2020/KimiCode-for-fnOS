import fcntl
from pathlib import Path
import signal
import time
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SANDBOX = ROOT / 'cmd/kimi-code-sandbox'


class SandboxTest(unittest.TestCase):
    def setUp(self):
        app_tmp = tempfile.TemporaryDirectory(prefix='.apptemp-', dir=ROOT)
        self.addCleanup(app_tmp.cleanup)
        self.tmp_root = Path(app_tmp.name).resolve()
        self.tmp_root.chmod(0o700)
        self.launcher = [SANDBOX, '--tmp-root', self.tmp_root]

    def test_launcher_requires_private_application_tmp(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            project = Path(folder)
            link = project / 'tmp'
            link.symlink_to(self.tmp_root)
            for args in ([], ['--tmp-root', '/tmp'], ['--tmp-root', '/var/tmp'],
                         ['--tmp-root', link], ['--tmp-root', project / 'missing']):
                failed = subprocess.run([SANDBOX, *args, '--project', project, '--', '/bin/true'],
                                        env={'PATH': '/usr/bin:/bin'}, capture_output=True, timeout=10)
                self.assertNotEqual(failed.returncode, 0, args)

    def test_filtered_launcher_env_keeps_app_mounts(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            # The engine retains PATH but filters out KIMI_CODE_CACHE_DIR.
            probe = '''import os, sys
from pathlib import Path
with open('/proc/self/mountinfo') as f:
    mounts = {fields[4]: fields[3] for fields in map(str.split, f)}
for dest, prefix in [('/', 'kimicode-fnos-ns.'), ('/var/tmp', 'kimicode-tmp.')]:
    assert mounts[dest].split('/')[-2] == sys.argv[1] and Path(mounts[dest]).name.startswith(prefix), mounts[dest]
assert not Path('/etc/shadow').exists()
assert not Path('/etc/ssh').exists()
assert not Path('/etc/gitconfig').exists()
import ssl
assert ssl.create_default_context().get_ca_certs()
'''
            result = subprocess.run([*self.launcher, '--project', folder, '--', '/usr/bin/python3',
                                     '-c', probe, self.tmp_root.name], env={'PATH': '/usr/bin:/bin'},
                                    capture_output=True, text=True, timeout=20)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(list(self.tmp_root.iterdir()), [])

    def test_host_root_cannot_be_authorized_as_a_project(self):
        result = subprocess.run(
            [*self.launcher, '--project', '/', '--', '/bin/true'],
            env={'PATH': '/usr/bin:/bin'}, capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn('不能把宿主根目录作为项目', result.stderr)

    def test_proc_root_cannot_reach_unmounted_host_files(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-test-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            cache = root / 'cache'
            project.mkdir()
            cache.mkdir()
            (project / 'sentinel').write_text('project-data')
            outside = root / 'outside.txt'
            outside.write_text('outside-data')
            result = subprocess.run(
                [*self.launcher, '--project', project, '--', '/bin/sh', '-c',
                 'test "$(cat "$1")" = project-data && printf updated > "$1" && '
                 '! test -e "$2" && ! test -e "/proc/1/root$2" && '
                 '! test -e "/proc/self/root$2"',
                 'probe', project / 'sentinel', outside],
                env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)},
                capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(result.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')
            self.assertEqual((project / 'sentinel').read_text(), 'updated')

    def test_nested_launcher_switches_root_without_host_sbin(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-nested-', dir=ROOT) as folder:
            outer = Path(folder).resolve()
            inner = outer / 'inner'
            tmp = outer / 'app-tmp'
            inner.mkdir()
            tmp.mkdir(mode=0o700)
            tmp.chmod(0o700)
            (outer / 'outer-only').write_text('outer')
            for source in (SANDBOX, SANDBOX.with_name('runtime-environment.py')):
                shutil.copy(source, outer)
            # The outer launcher must work without exposing the host's /usr/sbin.
            # The inner one receives only the nested project, not its parent.
            outer_probe = '''
                test ! -e /usr/sbin/pivot_root
                test -f "$1/outer-only"
                test ! -w /bin/bash
                test ! -w /usr/bin/bash
                shift
                exec "$@"
            '''
            inner_probe = '''
                test ! -e "$1/outer-only"
                test ! -e /.oldroot
                printf ok > "$1/inner/result"
            '''
            result = subprocess.run(
                [*self.launcher, '--project', outer, '--', '/bin/bash', '-ec', outer_probe, 'outer', outer,
                 outer / SANDBOX.name, '--tmp-root', tmp, '--project', inner, '--',
                 '/bin/sh', '-ec', inner_probe, 'inner', outer],
                env={'PATH': '/usr/bin:/bin'}, capture_output=True, text=True, timeout=20,
            )
            busybox = Path('/usr/bin/busybox')
            if busybox.is_file() and 'pivot_root' in subprocess.check_output([busybox, '--list'], text=True).splitlines():
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((inner / 'result').read_text(), 'ok')
            else:
                self.assertNotEqual(result.returncode, 0)
                self.assertRegex(result.stderr, '缺少可用的 pivot_root|BusyBox 无法切换沙箱根目录')
                self.assertFalse((inner / 'result').exists())
            self.assertEqual(list(tmp.iterdir()), [])
            self.assertEqual(list(self.tmp_root.iterdir()), [])

    def _run_inside_with_pivot_fixtures(self, pivot_root, busybox):
        # Overlay /usr/sbin and /usr/bin only inside a private mount namespace so
        # fixture tools can sit at the launcher's fixed paths without touching host files.
        bootstrap = '''
import subprocess, sys
sbin_dir, upper, work, script, root, private_tmp, project = sys.argv[1:8]
subprocess.run(['mount', '--make-rprivate', '/'], check=True)
subprocess.run(['mount', '--bind', sbin_dir, '/usr/sbin'], check=True)
subprocess.run(['mount', '-t', 'overlay', 'overlay', '-o',
                f'lowerdir=/usr/bin,upperdir={upper},workdir={work}', '/usr/bin'], check=True)
outer_only = project + '/../outer-only'
cmd = [script, '--inside', root, '/bin/sh', '--private-tmp', private_tmp, project, '--',
       '-c', 'test ! -e /.oldroot && test ! -e "$2" && printf ok > "$1/result"', 'probe', project, outer_only]
sys.exit(subprocess.run(cmd).returncode)
'''
        with tempfile.TemporaryDirectory(prefix='.sandbox-pivot-', dir=ROOT) as tmp:
            folder = Path(tmp).resolve()
            shutil.copy2(SANDBOX, folder / 'kimi-code-sandbox')
            shutil.copy2(SANDBOX.with_name('runtime-environment.py'), folder / 'runtime-environment.py')
            (folder / 'real-bin').mkdir()
            shutil.copy2('/usr/bin/busybox', folder / 'real-bin/busybox')
            (folder / 'outer-only').write_text('host-only')
            for relative in ('root/proc', 'private-tmp', 'project', 'sbin', 'upper', 'work'):
                (folder / relative).mkdir(parents=True)
            log = folder / 'project' / 'calls.log'
            result_file = folder / 'project' / 'result'
            for path, body in ((folder / 'sbin/pivot_root', pivot_root),
                               (folder / 'upper/busybox', busybox)):
                if body is not None:
                    path.write_bytes(body if isinstance(body, bytes) else body.encode())
                    path.chmod(0o755)
            env = {'PATH': '/usr/bin:/bin', 'PIVOT_LOG': str(log),
                   'PIVOT_REAL': str(folder / 'real-bin/busybox')}
            args = ['unshare', '--user', '--map-root-user', '--mount', '--pid', '--fork', '--kill-child',
                    '/usr/bin/python3', '-I', '-B', '-c', bootstrap,
                    folder / 'sbin', folder / 'upper', folder / 'work', folder / 'kimi-code-sandbox',
                    folder / 'root', folder / 'private-tmp', folder / 'project']
            completed = subprocess.run([str(arg) for arg in args], env=env,
                                       capture_output=True, text=True, timeout=20)
            calls = log.read_text() if log.exists() else ''
            result = result_file.read_text() if result_file.exists() else None
            return completed, calls, result

    def test_zero_byte_pivot_root_placeholder_uses_busybox_fallback(self):
        busybox = ('#!/bin/sh\nprintf "busybox:%s\\n" "$*" >> "$PIVOT_LOG"\n'
                   'exec "$PIVOT_REAL" "$@"\n')
        completed, calls, result = self._run_inside_with_pivot_fixtures(b'', busybox)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertEqual(calls, 'busybox:pivot_root . .oldroot\n')
        self.assertEqual(result, 'ok')

    def test_pivot_root_returning_zero_without_switching_root_is_rejected(self):
        pivot_root = '#!/bin/sh\nprintf "pivot_root:%s\\n" "$*" >> "$PIVOT_LOG"\nexit 0\n'
        busybox = ('#!/bin/sh\nprintf "busybox:%s\\n" "$*" >> "$PIVOT_LOG"\n'
                   'exec "$PIVOT_REAL" "$@"\n')
        completed, calls, result = self._run_inside_with_pivot_fixtures(pivot_root, busybox)
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn('沙箱根目录切换未生效', completed.stderr)
        self.assertEqual(calls, 'pivot_root:. .oldroot\n')
        self.assertIsNone(result)

    def test_failing_valid_pivot_root_does_not_retry_busybox(self):
        pivot_root = '#!/bin/sh\nprintf "pivot_root:%s\\n" "$*" >> "$PIVOT_LOG"\nexit 7\n'
        busybox = ('#!/bin/sh\nprintf "busybox:%s\\n" "$*" >> "$PIVOT_LOG"\n'
                   'exec "$PIVOT_REAL" "$@"\n')
        completed, calls, result = self._run_inside_with_pivot_fixtures(pivot_root, busybox)
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn('切换沙箱根目录失败', completed.stderr)
        self.assertEqual(calls, 'pivot_root:. .oldroot\n')
        self.assertIsNone(result)

    def test_zero_byte_busybox_placeholder_is_not_used(self):
        completed, calls, result = self._run_inside_with_pivot_fixtures(None, b'')
        self.assertEqual(completed.returncode, 1, completed.stderr)
        self.assertIn('缺少可用的 pivot_root', completed.stderr)
        self.assertEqual(calls, '')
        self.assertIsNone(result)

    def test_sandbox_reads_host_dns_resolv_conf_readonly(self):
        host_resolv = Path('/etc/resolv.conf').resolve(strict=True).read_bytes()
        self.assertTrue(host_resolv.strip())
        with tempfile.TemporaryDirectory(prefix='.sandbox-test-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            cache = root / 'cache'
            project.mkdir()
            cache.mkdir()
            (project / 'expected-resolv').write_bytes(host_resolv)
            result = subprocess.run(
                [*self.launcher, '--project', project, '--', '/bin/sh', '-c',
                 'test -f /etc/resolv.conf && test -f "$(readlink -f /etc/resolv.conf)" && '
                 'test "$(cat /etc/resolv.conf)" = "$(cat "$1")" && '
                 'python3 -c "import socket; socket.getaddrinfo(\'localhost\', None)" && '
                 '! sh -c \'printf x >> /etc/resolv.conf\'',
                 'probe', project / 'expected-resolv'],
                env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)},
                capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(result.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')

    def test_sandbox_git_safe_directory_scoped_to_mounted_projects(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-test-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            other = root / 'not-mounted'
            cache = root / 'cache'
            for directory in (project, other, cache):
                directory.mkdir()
            subprocess.run(['git', 'init', '-q', str(project)], check=True)
            (project / 'file.txt').write_text('content')
            subprocess.run(['git', '-C', str(project), 'add', 'file.txt'], check=True)
            probe = (
                'import subprocess, sys; '
                'proj, outside = sys.argv[1], sys.argv[2]; '
                's = subprocess.run(["git", "-C", proj, "status", "--short"], capture_output=True, text=True); '
                'assert s.returncode == 0, (s.returncode, s.stderr); '
                'c = subprocess.run(["git", "config", "--global", "--get-all", "safe.directory"], capture_output=True, text=True); '
                'dirs = set(c.stdout.splitlines()) if c.returncode == 0 else set(); '
                'assert proj in dirs, dirs; '
                'assert outside not in dirs and "*" not in dirs, dirs'
            )
            result = subprocess.run(
                [*self.launcher, '--project', str(project), '--', '/usr/bin/env',
                 'GIT_TEST_ASSUME_DIFFERENT_OWNER=1', '/usr/bin/python3', '-c', probe,
                 str(project), str(other)],
                env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)},
                capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(result.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')

    def test_web_git_cancel_releases_manifest_and_stops_git(self):
        with tempfile.TemporaryDirectory(dir=ROOT) as folder:
            project = Path(folder).resolve()
            shim = self.tmp_root / 'web-git'
            shim.mkdir()
            (shim / 'git').symlink_to(SANDBOX)
            manifest = shim / 'mounts'
            info = project.stat()
            manifest.write_bytes(f'{info.st_dev}:{info.st_ino}\0{project}\0'.encode())
            manifest.chmod(0o600)
            env = {'PATH': '/usr/bin:/bin', 'KIMICODE_SANDBOX_TMP': str(self.tmp_root)}
            for sig in (signal.SIGTERM, signal.SIGKILL):
                with manifest.open() as lock, subprocess.Popen(
                        [shim / 'git', 'hash-object', '--stdin'], cwd=project, env=env,
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                    try:
                        children = Path(f'/proc/{child.pid}/task/{child.pid}/children')
                        deadline = time.monotonic() + 5
                        git = None
                        while child.poll() is None and time.monotonic() < deadline:
                            for parent in children.read_text().split():
                                try:
                                    pids = Path(f'/proc/{parent}/task/{parent}/children').read_text()
                                    for pid in pids.split():
                                        proc = Path('/proc') / pid
                                        if (proc / 'comm').read_text().strip() == 'git':
                                            git = proc
                                except FileNotFoundError:
                                    pass
                            if git:
                                break
                            time.sleep(.02)
                        self.assertIsNotNone(git)
                        self.assertFalse((git / 'fd/9').exists())
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        child.send_signal(sig)
                        child.wait(timeout=4)
                        deadline = time.monotonic() + 3
                        while (git / 'exe').exists() and time.monotonic() < deadline:
                            time.sleep(.02)
                        self.assertFalse((git / 'exe').exists())
                        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    finally:
                        if child.poll() is None:
                            child.kill()
                        child.communicate(timeout=4)
            self.assertEqual(list((self.tmp_root / 'web-git-root').iterdir()), [])

    def test_web_git_tower_worktree_and_reload(self):
        # Use the same execFile + cwd + inherited env as Tower, outside exec-server.
        with tempfile.TemporaryDirectory(prefix='.sandbox-tower-', dir=ROOT) as tmp:
            root = Path(tmp).resolve()
            repo = root / '授权 仓库'
            sibling = root / '授权 仓库-旧'
            cache = root / 'cache'
            shim = cache / 'web-git'
            home = root / 'private-home'
            index_dir = self.tmp_root / 'tower-wip-index-AbC123'
            for folder in (repo, sibling, shim, home, index_dir):
                folder.mkdir(parents=True, mode=0o700)
            (shim / 'git').symlink_to(SANDBOX)
            (home / 'sentinel').write_text('private')
            manifest = shim / 'mounts'

            def authorize(path):
                info = path.stat()
                temp = shim / 'next'
                temp.write_bytes(f'{info.st_dev}:{info.st_ino}\0{path}\0'.encode())
                temp.chmod(0o600)
                temp.replace(manifest)

            authorize(repo)
            env = {'PATH': f'{shim}:/usr/bin:/bin', 'HOME': str(home),
                   'KIMICODE_SANDBOX_TMP': str(self.tmp_root), 'TMPDIR': str(self.tmp_root),
                   'GIT_TEST_ASSUME_DIFFERENT_OWNER': '1'}
            for path in (repo, sibling):
                subprocess.run(['git', 'init', '-q', '-b', 'main', path], check=True)
            before = subprocess.run(['/usr/bin/git', 'rev-parse', '--is-inside-work-tree'],
                                    cwd=repo, env=env, capture_output=True, text=True)
            self.assertIn('dubious ownership', before.stderr)
            probe = r'''
const {execFile} = require('node:child_process');
const {promisify} = require('node:util');
const fs = require('node:fs');
const assert = require('node:assert/strict');
const repo = process.cwd(), tree = repo + '/.tower/worktrees/task';
async function git(cwd, args, extra = {}) {
  const {stdout} = await promisify(execFile)('git', args, {cwd, env: {...process.env, ...extra}});
  return stdout.trim();
}
(async () => {
  assert.equal(await git(repo, ['rev-parse', '--is-inside-work-tree']), 'true');
  assert.equal(await git(repo, ['config', '--global', '--get-all', 'safe.directory']), repo);
  fs.mkdirSync(repo + '/nested');
  assert.equal(await git(repo + '/nested', ['rev-parse', '--show-toplevel']), repo);
  const kap = process.env.TMPDIR + '/kimi-worktree-index-AB1234';
  fs.mkdirSync(kap, {mode: 0o700});
  const kapEnv = {GIT_INDEX_FILE: kap + '/index', GIT_OPTIONAL_LOCKS: '0'};
  await git(repo, ['read-tree', '--empty'], kapEnv);
  const empty = await git(repo, ['write-tree'], kapEnv);
  const snapshot = await git(repo, ['commit-tree', empty, '-m', 'setup'], {
    GIT_AUTHOR_NAME: 'worktree-setup', GIT_COMMITTER_NAME: 'worktree-setup',
    GIT_AUTHOR_EMAIL: 'worktree-setup@localhost', GIT_COMMITTER_EMAIL: 'worktree-setup@localhost',
  });
  assert.equal(await git(repo, ['show', '-s', '--format=%an/%ce', snapshot]), 'worktree-setup/worktree-setup@localhost');
  assert.ok(fs.existsSync(kapEnv.GIT_INDEX_FILE));
  assert.equal(await git(repo, ['config', '--global', '--list']), 'safe.directory=' + repo);
  await git(repo, ['config', 'user.name', 'Test']);
  await git(repo, ['config', 'user.email', 'test@example.invalid']);
  fs.writeFileSync(repo + '/base', 'base');
  await git(repo, ['add', 'base']);
  await git(repo, ['commit', '-qm', 'base']);
  fs.writeFileSync(repo + '/base', 'dirty');
  const env = {GIT_INDEX_FILE: process.env.TMPDIR + '/tower-wip-index-AbC123/index', GIT_LITERAL_PATHSPECS: '1'};
  await git(repo, ['read-tree', 'HEAD'], env);
  await git(repo, ['add', '-A', '--', 'base'], env);
  const id = await git(repo, ['write-tree'], env);
  await git(repo, ['commit-tree', id, '-p', 'HEAD', '-m', 'snapshot'], env);
  assert.ok(fs.existsSync(env.GIT_INDEX_FILE));
  assert.equal(await git(repo, ['show', ':base']), 'base');
  assert.equal(fs.readFileSync(repo + '/base', 'utf8'), 'dirty');
  await git(repo, ['worktree', 'add', tree, '-b', 'feature', 'main']);
  assert.equal(await git(tree, ['rev-parse', '--show-toplevel']), tree);
  assert.equal(await git(tree, ['rev-parse', '--abbrev-ref', 'HEAD']), 'feature');
  fs.writeFileSync(tree + '/result', 'reviewed');
  await git(tree, ['add', 'result']);
  await git(tree, ['commit', '-qm', 'feature']);
  assert.equal(await git(repo, ['diff', '--name-only', 'main...feature']), 'result');
  await git(repo, ['merge', '--no-ff', 'feature', '-m', 'merge']);
  await git(repo, ['worktree', 'remove', '--force', tree]);
  assert.equal(fs.readFileSync(repo + '/result', 'utf8'), 'reviewed');
  assert.ok(!fs.existsSync(tree));
})().catch(e => {console.error(e);process.exitCode = 1});
'''
            result = subprocess.run([shutil.which('node'), '-e', probe], env=env, cwd=repo,
                                    capture_output=True, text=True, timeout=80)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((home / '.gitconfig').exists())

            def check(path, ok, **extra):
                result = subprocess.run(['git', 'rev-parse', '--is-inside-work-tree'], cwd=path,
                                        env={**env, **extra}, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode == 0, ok, result.stderr)

            check(sibling, False)
            check(repo, False, GIT_INDEX_FILE=str(home / 'sentinel'))
            authorize(sibling)
            check(repo, False)
            check(sibling, True)
            for cwd, target, ok in [(repo, sibling, True), (sibling, repo, False)]:
                result = subprocess.run(['git', '-C', target, 'rev-parse', '--show-toplevel'], cwd=cwd,
                                        env=env, capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode == 0, ok, result.stderr)
                if ok:
                    self.assertEqual(result.stdout.strip(), str(target))
            sibling.rename(root / 'old')
            sibling.mkdir()
            subprocess.run(['git', 'init', '-q', sibling], check=True)
            check(sibling, False)
            manifest.unlink()
            check(sibling, False)
            self.assertEqual((home / 'sentinel').read_text(), 'private')
            self.assertEqual(list(cache.glob('kimicode-*')), [])

    def test_sandbox_tmpdir_dev_shm_and_python_reuse(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-test-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            cache = root / 'cache'
            shared = root / 'shared-tmp'
            for directory in (project, cache, shared):
                directory.mkdir()
            shared.chmod(0o700)
            probe = '''
import os
import subprocess
import tempfile
import multiprocessing.shared_memory as shm

tmpdir = os.environ.get("TMPDIR", "")
assert tmpdir == "/var/tmp" and os.path.isdir(tmpdir) and os.access(tmpdir, os.W_OK), tmpdir
assert os.path.realpath(tmpdir) == tmpdir, tmpdir
sv = os.statvfs(tmpdir)
assert sv.f_blocks * sv.f_frsize > 512 * 1024 * 1024, sv.f_blocks * sv.f_frsize
with tempfile.NamedTemporaryFile(dir=tmpdir) as f:
    f.write(b"x" * (2 * 1024 * 1024))
    f.flush()
    f.seek(0)
    assert len(f.read()) == 2 * 1024 * 1024
leftover = os.path.join(tmpdir, "leftover-for-cleanup")
os.mkdir(leftover)
with open(os.path.join(leftover, "file"), "w") as f:
    f.write("residue")
sm = shm.SharedMemory(create=True, size=64)
other = None
try:
    sm.buf[:4] = b"test"
    other = shm.SharedMemory(name=sm.name)
    assert bytes(other.buf[:4]) == b"test"
finally:
    if other is not None:
        other.close()
    sm.close()
    sm.unlink()
p1 = subprocess.run(["python", "--version"], capture_output=True, text=True)
p3 = subprocess.run(["python3", "--version"], capture_output=True, text=True)
assert p1.returncode == 0 and (p1.stdout or p1.stderr) == (p3.stdout or p3.stderr)
'''
            result = subprocess.run(
                [*self.launcher, '--shared-tmp', str(shared), '--project', str(project), '--',
                 '/usr/bin/python3', '-c', probe],
                env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)},
                capture_output=True, text=True, timeout=25,
            )
            self.assertEqual(result.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')
            self.assertEqual(list(cache.glob('kimicode-tmp.*')), [])

    def test_shared_kimi_tmp_survives_environment_restarts(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-test-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            cache = root / 'cache'
            shared = root / 'shared-tmp'
            project.mkdir()
            cache.mkdir()
            shared.mkdir(mode=0o700)
            env = {'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)}
            first = subprocess.run(
                [*self.launcher, '--shared-tmp', shared, '--project', project, '--', '/bin/sh', '-c',
                 'mkdir -p "$TMPDIR/kimi-code/attachments" && '
                 'printf report-body > "$TMPDIR/kimi-code/attachments/report.md" && '
                 'printf disposable > "$TMPDIR/scratch" && printf disposable > /tmp/scratch'],
                env=env, capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(first.returncode, 0, first.stderr)
            second = subprocess.run(
                [*self.launcher, '--shared-tmp', shared, '--project', project, '--', '/bin/sh', '-c',
                 'test "$(cat /tmp/kimi-code/attachments/report.md)" = report-body && '
                 'test /tmp/kimi-code -ef "$TMPDIR/kimi-code" && '
                 '! test -e "$TMPDIR/scratch" && ! test -e /tmp/scratch'],
                env=env, capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(second.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')
            self.assertEqual(
                (shared / 'attachments' / 'report.md').read_text(), 'report-body',
            )

    def test_engine_directory_cannot_be_remounted_writable(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-remount-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            cache = root / 'cache'
            engine = root / 'engines' / '2.10.1-o1-node'
            (engine / 'package' / 'dist').mkdir(parents=True)
            project.mkdir()
            cache.mkdir()
            (engine / 'package' / 'dist' / 'main.mjs').write_text('// engine entry\n')
            launcher = engine / 'kimi'
            launcher.write_text('#!/bin/sh\nexec /bin/sh "$@"\n')
            launcher.chmod(0o755)
            probe = (
                'python3 -c \'import sys; caps=[int(l.split()[1],16) for l in '
                'open("/proc/self/status") if l.startswith(("CapEff:","CapBnd:","CapPrm:","CapInh:","CapAmb:"))]; '
                'sys.exit(1 if any(c & (1 << 21) for c in caps) else 0)\' && '
                '! mount -o remount,bind,rw "$1" && '
                '! unshare --user --map-root-user --mount mount -o remount,bind,rw "$1" && '
                '! touch "$1/.rw-probe" && printf ok > "$2/allowed"'
            )
            result = subprocess.run(
                [*self.launcher, '--project', project, '--', launcher, '-c', probe, 'probe', engine, project],
                env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)},
                capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(result.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')
            self.assertEqual((project / 'allowed').read_text(), 'ok')
            self.assertFalse((engine / '.rw-probe').exists())

    @unittest.skipUnless(any(Path('/').glob('vol*/@appcenter/python3*/bin/python3')), 'fnOS Python suite is absent')
    def test_fnos_python_and_pip_reuse_readonly_runtime(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-python-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'; project.mkdir()
            cache = root / 'cache'; cache.mkdir()
            result = subprocess.run(
                [*self.launcher, '--project', project, '--', '/bin/bash', '-c',
                 'python3 --version && pip3 --version && git --version && '
                 'python_bin=$(readlink -f "$(command -v python3)") && '
                 'case "$python_bin" in /vol*/@appcenter/python3*/bin/python*) '
                 '! touch "${python_bin%/bin/*}/bin/sandbox-write-probe" ;; *) exit 1 ;; esac'],
                env={'PATH':'/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR':str(cache)},
                capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(result.returncode, 0, result.stderr)

    @unittest.skipUnless(
        shutil.which('node') or any(Path('/').glob('vol*/@appcenter/nodejs_v24/bin/node')),
        'Node.js is not installed on this host',
    )
    def test_node_tools_and_existing_project_dependencies_are_reused(self):
        with tempfile.TemporaryDirectory(prefix='.sandbox-test-', dir=ROOT) as tmp:
            root = Path(tmp)
            project = root / 'project'
            cache = root / 'cache'
            package = project / 'node_modules' / 'reused-package'
            package.mkdir(parents=True)
            cache.mkdir()
            (package / 'index.js').write_text("module.exports = 'project-dependency';\n")
            result = subprocess.run(
                [*self.launcher, '--project', project, '--', '/bin/sh', '-c',
                 'node --version && npm --version && '
                 'node -e "const assert = require(\'node:assert\'); '
                 'assert.equal(require(process.argv[1]), \'project-dependency\')" "$1" && '
                 'node_bin=$(readlink -f "$(command -v node)") && '
                 'case "$node_bin" in /vol*/@appcenter/nodejs_v24/bin/node) '
                 '! touch "${node_bin%/bin/node}/bin/sandbox-write-probe" ;; esac',
                 'probe', package],
                env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': str(cache)},
                capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(result.returncode, 0,
                             f'stdout={result.stdout!r} stderr={result.stderr!r}')


if __name__ == '__main__':
    unittest.main()
