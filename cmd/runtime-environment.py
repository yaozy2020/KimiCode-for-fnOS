"""Probe existing host and sandbox tools without installing or modifying them."""
import concurrent.futures
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

# Only these fnOS suites can be mounted by kimi-code-sandbox.
FAMILIES = ('python3*', 'nodejs_v*', 'git', 'go', 'golang', 'rust', 'jdk*', 'java*', 'php8*')
RUNTIME_ROOT = re.compile(r'vol[1-9][0-9]*/@appcenter/'
                          r'(nodejs_v[0-9]+|python3[0-9]*|git|go|golang|rust|jdk[0-9]*|java[0-9]*|php8[0-9]*)')
SYSTEM_BINS = (Path('/usr/local/bin'), Path('/usr/bin'), Path('/bin'))
SYSTEM_LIBS = tuple(map(Path, ('/lib/x86_64-linux-gnu', '/usr/lib/x86_64-linux-gnu',
                               '/lib64', '/usr/lib64', '/lib', '/usr/lib')))
SANDBOX_PROBE_TIMEOUT = 45
TOOLS = (
    ('node', 'Node.js', ('node',), ('--version',)),
    ('npm', 'npm', ('npm',), ('--version',)),
    ('python', 'Python', ('python3',), ('--version',)),
    ('pip', 'pip', ('pip3', 'pip'), ('--version',)),
    ('git', 'Git', ('git',), ('--version',)),
    ('shell', 'Shell', ('bash', 'sh'), ('--version',)),
    ('go', 'Go', ('go',), ('version',)),
    ('rust', 'Rust', ('rustc',), ('--version',)),
    ('java', 'Java', ('java',), ('-version',)),
    ('php', 'PHP', ('php',), ('--version',)),
)


def package_roots(root=Path('/')):
    # Prefer the registered target when a suite is present on several volumes.
    roots = {}
    for family in FAMILIES:
        registered = sorted((root / 'var/apps').glob(family + '/target'))
        volumes = sorted(root.glob('vol*/@appcenter/' + family))
        for path in registered + volumes:
            try:
                suite = path.resolve(strict=True)
                if RUNTIME_ROOT.fullmatch(str(suite.relative_to(root))) and (suite / 'bin').is_dir():
                    roots.setdefault(suite.name, suite)
            except (OSError, RuntimeError, ValueError):
                continue
    return list(roots.values())


def unique_dirs(paths):
    seen = set()
    for path in paths:
        try:
            real = path.resolve(strict=True)
            if real.is_dir() and real not in seen:
                seen.add(real)
                yield path
        except (OSError, RuntimeError):
            continue


def package_bins(roots=None):
    # Keep older suites mounted for explicit paths and shebangs, but inject
    # only one version per family. Compare 312 vs 39 and v24 vs v9 numerically.
    selected = {}
    if roots is None:
        roots = package_roots()
    for suite in roots:
        family = suite.name.rstrip('0123456789')
        version = int(suite.name[len(family):] or 0)
        program = {'nodejs_v': 'node', 'python': 'python3'}.get(family)
        folder = suite / 'bin'
        if program and (not (folder / program).is_file() or not os.access(folder / program, os.X_OK)):
            continue
        if family not in selected or version > selected[family][0]:
            selected[family] = (version, folder)
    return list(unique_dirs(folder for _, folder in selected.values()))


def runtime_paths(roots=None):
    bins = package_bins(roots)
    libs = [folder.parent / 'lib' for folder in bins if (folder.parent / 'lib').is_dir()]
    # LD_LIBRARY_PATH precedes the loader cache. Keep system OpenSSL and other
    # system libraries ahead of the suites, and leave the default alone without suites.
    path = os.pathsep.join(map(str, unique_dirs([*bins, *SYSTEM_BINS])))
    library_path = os.pathsep.join(map(str, unique_dirs([*SYSTEM_LIBS, *libs]))) if libs else ''
    return path, library_path


def probe_tool(spec, env):
    key, label, programs, arguments = spec
    folders = [Path(folder) for folder in env['PATH'].split(os.pathsep) if folder]
    candidates = (folder / program for program in programs for folder in folders)
    seen = set()
    reason = 'missing'
    for candidate in candidates:
        try:
            path = candidate.resolve(strict=True)
            if path in seen or not path.is_file():
                continue
            seen.add(path)
            if not os.access(path, os.X_OK):
                reason = 'permission'
                continue
            result = subprocess.run([candidate, *arguments], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                    env=env, timeout=5, check=False)
            # Return only a numeric version, never arbitrary command output.
            match = re.search(rb'\b(?:v)?([0-9]+(?:\.[0-9]+){1,3})\b', result.stdout[:4096])
            if result.returncode != 0 or match is None:
                reason = 'probe_failed'
                continue
            version = match[1].decode('ascii')
            return {'id': key, 'name': label, 'available': True, 'path': str(path),
                    'version': version, 'reason': None}
        except FileNotFoundError:
            continue
        except PermissionError:
            reason = 'permission'
        except (OSError, subprocess.SubprocessError):
            reason = 'probe_failed'
    return {'id': key, 'name': label, 'available': False, 'path': None, 'version': None, 'reason': reason}


def probe(paths=None):
    path, library_path = paths if paths is not None else runtime_paths()
    env = {'PATH': path, 'LD_LIBRARY_PATH': library_path, 'HOME': '/tmp',
           'LANG': 'C.UTF-8', 'PYTHONDONTWRITEBYTECODE': '1'}
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        return list(pool.map(lambda spec: probe_tool(spec, env), TOOLS))


def report(sandbox, parent):
    host = probe()
    sandbox_tools = None
    sandbox_status = 'unavailable'
    sandbox_reason = None
    if sandbox and Path(sandbox).is_file():
        with tempfile.TemporaryDirectory(prefix='.environment-', dir=parent) as folder:
            # The script itself is sent as code, no project or runtime file is
            # executed from a user-supplied location.
            code = Path(__file__).read_text()
            try:
                result = subprocess.run(
                    [sandbox, '--project', folder, '--', '/usr/bin/python3', '-I', '-B', '-c', code, '--probe'],
                    stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                    timeout=SANDBOX_PROBE_TIMEOUT,
                    env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': folder})
                if result.returncode != 0:
                    sandbox_status = 'probe_failed'
                    sandbox_reason = 'exit_nonzero'
                else:
                    try:
                        parsed = json.loads(result.stdout)
                        if not isinstance(parsed, list):
                            raise ValueError('probe result is not a list')
                    except (ValueError, UnicodeError):
                        sandbox_status = 'probe_failed'
                        sandbox_reason = 'invalid_output'
                    else:
                        sandbox_tools = parsed
                        sandbox_status = 'verified'
            except subprocess.TimeoutExpired:
                sandbox_status = 'probe_failed'
                sandbox_reason = 'timeout'
            except (OSError, subprocess.SubprocessError):
                sandbox_status = 'probe_failed'
                sandbox_reason = 'spawn_failed'
    return {'host': host, 'sandbox': sandbox_tools, 'sandbox_status': sandbox_status,
            'sandbox_reason': sandbox_reason}


if __name__ == '__main__':
    if sys.argv[1:] == ['--sandbox-paths']:
        roots = package_roots()
        # Fixed system paths and validated suite names contain no newlines.
        print(*runtime_paths(roots), *roots, sep='\n')
    elif sys.argv[1:] == ['--probe']:
        # Measure the paths actually injected after pivot_root.
        print(json.dumps(probe((os.environ['PATH'], os.environ['LD_LIBRARY_PATH']))))
