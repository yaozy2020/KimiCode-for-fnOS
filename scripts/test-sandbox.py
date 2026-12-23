from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SANDBOX = ROOT / 'cmd/kimi-code-sandbox'


class SandboxTest(unittest.TestCase):
    def test_host_root_cannot_be_authorized_as_a_project(self):
        result = subprocess.run(
            [SANDBOX, '--project', '/', '--', '/bin/true'],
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
                [SANDBOX, '--project', project, '--', '/bin/sh', '-c',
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
                [SANDBOX, '--project', project, '--', '/bin/sh', '-c',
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
                [SANDBOX, '--shared-tmp', shared, '--project', project, '--', '/bin/sh', '-c',
                 'mkdir -p /tmp/kimi-code/attachments && '
                 'printf report-body > /tmp/kimi-code/attachments/report.md && '
                 'printf disposable > /tmp/scratch'],
                env=env, capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(first.returncode, 0, first.stderr)
            second = subprocess.run(
                [SANDBOX, '--shared-tmp', shared, '--project', project, '--', '/bin/sh', '-c',
                 'test "$(cat /tmp/kimi-code/attachments/report.md)" = report-body && '
                 '! test -e /tmp/scratch'],
                env=env, capture_output=True, text=True, timeout=20,
            )
            self.assertEqual(second.returncode, 0,
                             f'stdout={second.stdout!r} stderr={second.stderr!r}')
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
                [SANDBOX, '--project', project, '--', launcher, '-c', probe, 'probe', engine, project],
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
                [SANDBOX, '--project', project, '--', '/bin/bash', '-c',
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
                [SANDBOX, '--project', project, '--', '/bin/sh', '-c',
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
