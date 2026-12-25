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
SUITE_EXECUTABLES = (
    (re.compile(r'nodejs_v[0-9]+'), 'nodejs_v', ('node',)),
    (re.compile(r'python3[0-9]*'), 'python', ('python3',)),
    (re.compile(r'git'), 'git', ('git',)),
    (re.compile(r'go'), 'go', ('go',)),
    (re.compile(r'golang'), 'golang', ('go',)),
    (re.compile(r'rust'), 'rust', ('rustc',)),
    (re.compile(r'jdk[0-9]*'), 'jdk', ('java',)),
    (re.compile(r'java[0-9]*'), 'java', ('java',)),
    (re.compile(r'php8[0-9]*'), 'php', ('php',)),
)
SYSTEM_BINS = (Path('/usr/bin'), Path('/bin'))
SYSTEM_LIBS = tuple(map(Path, ('/lib/x86_64-linux-gnu', '/usr/lib/x86_64-linux-gnu',
                               '/lib64', '/usr/lib64', '/lib', '/usr/lib')))
SANDBOX_PROBE_TIMEOUT = 45
TOOLS = (
    ('node', 'Node.js', ('node',), ('--version',)),
    ('npm', 'npm', ('npm',), ('--version',)),
    ('python', 'Python', ('python3',), ('--version',)),
    ('pip', 'pip', ('pip3', 'pip'), ('--version',)),
    ('git', 'Git', ('git',), ('--version',)),
    ('gh', 'GitHub CLI', ('gh',), ('--version',)),
    ('shell', 'Shell', ('bash', 'sh'), ('--version',)),
    ('go', 'Go', ('go',), ('version',)),
    ('rust', 'Rust', ('rustc',), ('--version',)),
    ('java', 'Java', ('java',), ('-version',)),
    ('php', 'PHP', ('php',), ('--version',)),
)


def suite_spec(name):
    for pattern, family, programs in SUITE_EXECUTABLES:
        if pattern.fullmatch(name):
            return family, programs
    return None, ()


def suite_executable(suite, programs):
    folder = suite / 'bin'
    try:
        if not folder.resolve(strict=True).is_relative_to(suite):
            return None
    except (OSError, RuntimeError):
        return None
    for name in programs:
        candidate = folder / name
        try:
            resolved = candidate.resolve(strict=True)
            if (resolved.is_relative_to(suite) and resolved.is_file()
                    and os.access(candidate, os.X_OK)):
                return candidate
        except (OSError, RuntimeError):
            continue
    return None


def package_roots(root=Path('/')):
    # Prefer the registered target when a suite is present on several volumes.
    roots = {}
    try:
        base = root.resolve(strict=True)
    except (OSError, RuntimeError):
        return []
    for family in FAMILIES:
        registered = sorted((root / 'var/apps').glob(family + '/target'))
        volumes = sorted(root.glob('vol*/@appcenter/' + family))
        for path in registered + volumes:
            expected_name = path.parent.name if path.name == 'target' else path.name
            try:
                suite = path.resolve(strict=True)
                if suite.name != expected_name or not RUNTIME_ROOT.fullmatch(str(suite.relative_to(base))):
                    continue
                bin_dir = (suite / 'bin').resolve(strict=True)
                if bin_dir.is_dir() and bin_dir.is_relative_to(suite):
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
    # Prefer one Node/Python version. Other suites only fill gaps in the
    # system tools; their private library trees never enter the global path.
    selected = {}
    if roots is None:
        roots = package_roots()
    for suite in roots:
        family, programs = suite_spec(suite.name)
        if not family or suite_executable(suite, programs) is None:
            continue
        if family not in ('nodejs_v', 'python') and any(
                os.access(folder / programs[0], os.X_OK) for folder in SYSTEM_BINS):
            continue
        version = int(suite.name[len(family):] or 0)
        key = programs[0]
        if key not in selected or version > selected[key][0]:
            selected[key] = (version, suite / 'bin')
    return list(unique_dirs(folder for _, folder in selected.values()))


def sandbox_mount_roots(roots=None):
    # Mount every version with its own tool and canonical path so explicit
    # paths and /var/apps/<suite>/target shebangs keep working, without empty
    # directories or cross-package links.
    if roots is None:
        roots = package_roots()
    selected = []
    for suite in roots:
        family, programs = suite_spec(suite.name)
        if family is None or suite_executable(suite, programs) is None:
            continue
        try:
            if (suite.resolve(strict=True) == suite and len(suite.parents) >= 3
                    and RUNTIME_ROOT.fullmatch(str(suite.relative_to(suite.parents[2])))):
                selected.append(suite)
        except (OSError, RuntimeError, ValueError):
            continue
    return list(unique_dirs(selected))


def runtime_paths(roots=None):
    bins = package_bins(roots)
    libs = []
    for folder in bins:
        if suite_spec(folder.parent.name)[0] not in ('nodejs_v', 'python'):
            continue
        lib = folder.parent / 'lib'
        try:
            if lib.resolve(strict=True).is_relative_to(folder.parent.resolve(strict=True)) and lib.is_dir():
                libs.append(lib)
        except (OSError, RuntimeError):
            continue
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


def probe(paths=None, home=None, tmpdir=None):
    path, library_path = paths if paths is not None else runtime_paths()
    home = home or os.environ['HOME']
    tmpdir = tmpdir or os.environ['TMPDIR']
    env = {'PATH': path, 'LD_LIBRARY_PATH': library_path, 'HOME': home,
           'LANG': 'C.UTF-8', 'PYTHONDONTWRITEBYTECODE': '1'}
    if tmpdir:
        env['TMPDIR'] = tmpdir
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        return list(pool.map(lambda spec: probe_tool(spec, env), TOOLS))


def paths_overlap(left, right):
    return left == right or left in right.parents or right in left.parents


def report(sandbox, parent):
    tmp_value = os.environ.get('KIMICODE_SANDBOX_TMP')
    tmp_root = None
    if tmp_value:
        candidate = Path(tmp_value)
        if candidate.is_dir():
            tmp_root = candidate.resolve()
    # Host probes write caches/temp files only inside package-private storage.
    host_parent = tmp_root if tmp_root is not None else Path(parent)
    with tempfile.TemporaryDirectory(prefix='.environment-host-', dir=host_parent) as host_dir:
        home = Path(host_dir) / 'home'
        tmpdir = Path(host_dir) / 'tmp'
        home.mkdir(mode=0o700)
        tmpdir.mkdir(mode=0o700)
        home.chmod(0o700)
        tmpdir.chmod(0o700)
        host = probe(home=str(home), tmpdir=str(tmpdir))
    sandbox_tools = None
    sandbox_status = 'unavailable'
    sandbox_reason = None
    if sandbox and Path(sandbox).is_file() and tmp_root is not None and tmp_value:
        parent_path = Path(parent).resolve()
        if not paths_overlap(parent_path, tmp_root):
            with tempfile.TemporaryDirectory(prefix='.environment-', dir=parent_path) as folder:
                # The script itself is sent as code, no project or runtime file is
                # executed from a user-supplied location. The test project never
                # overlaps the tmpfs/mount root used by the sandbox launcher.
                code = Path(__file__).read_text()
                env = {'PATH': '/usr/bin:/bin', 'TMPDIR': str(tmp_root)}
                try:
                    result = subprocess.run(
                        [sandbox, '--tmp-root', tmp_value, '--project', folder, '--',
                         '/usr/bin/python3', '-I', '-B', '-c', code, '--probe'],
                        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                        timeout=SANDBOX_PROBE_TIMEOUT, env=env)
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
        print(*runtime_paths(roots), *sandbox_mount_roots(roots), sep='\n')
    elif sys.argv[1:] == ['--probe']:
        # Measure the paths actually injected after pivot_root.
        print(json.dumps(probe((os.environ['PATH'], os.environ.get('LD_LIBRARY_PATH', '')),
                               home=os.environ.get('HOME'), tmpdir=os.environ.get('TMPDIR'))))
