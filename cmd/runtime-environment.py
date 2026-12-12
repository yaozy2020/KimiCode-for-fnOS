"""Probe existing host and sandbox tools without installing or modifying them."""
import concurrent.futures
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

# Keep these package families aligned with kimi-code-sandbox. Never enumerate
# unrelated app data, containers or user-managed version-manager directories.
FAMILIES = ('nodejs_v*', 'python3*', 'git', 'go', 'golang', 'rust', 'jdk*', 'java*', 'php8*')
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


def package_bins():
    paths = []
    for family in FAMILIES:
        for prefix in ('/var/apps',):
            paths.extend(path / 'target/bin' for path in sorted(Path(prefix).glob(family)))
        for path in sorted(Path('/').glob('vol*/@appcenter/' + family)):
            paths.append(path / 'bin')
    # Prefer the highest fnOS Node/Python suite for project commands.
    return sorted(set(paths), key=lambda path: str(path), reverse=True)


def probe_tool(spec, bins):
    key, label, programs, arguments = spec
    candidates = []
    for program in programs:
        candidates.extend(folder / program for folder in bins)
        candidates.extend(Path(folder) / program for folder in ('/usr/local/bin', '/usr/bin', '/bin'))
        selected = shutil.which(program)
        if selected:
            candidates.append(Path(selected))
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
                                    env={'PATH': ':'.join(map(str, bins)) + ':/usr/local/bin:/usr/bin:/bin',
                                         'HOME': '/tmp', 'LANG': 'C.UTF-8', 'PYTHONDONTWRITEBYTECODE': '1',
                                         'LD_LIBRARY_PATH': ':'.join(str(folder.parent / 'lib') for folder in bins if (folder.parent / 'lib').is_dir())},
                                    timeout=5, check=False)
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


def probe():
    bins = package_bins()
    with concurrent.futures.ThreadPoolExecutor(max_workers=5) as pool:
        return list(pool.map(lambda spec: probe_tool(spec, bins), TOOLS))


def report(sandbox, parent):
    host = probe()
    sandbox_tools = None
    sandbox_status = 'unavailable'
    if sandbox and Path(sandbox).is_file():
        with tempfile.TemporaryDirectory(prefix='.environment-', dir=parent) as folder:
            # The script itself is sent as code, no project or runtime file is
            # executed from a user-supplied location.
            code = Path(__file__).read_text() + '\nprint(json.dumps(probe()))\n'
            result = subprocess.run([sandbox, '--project', folder, '--', '/usr/bin/python3', '-I', '-B', '-c', code],
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=25,
                                    env={'PATH': '/usr/bin:/bin', 'KIMI_CODE_CACHE_DIR': folder})
            if result.returncode == 0:
                try:
                    sandbox_tools = json.loads(result.stdout)
                    sandbox_status = 'verified'
                except (ValueError, UnicodeError):
                    sandbox_status = 'probe_failed'
            else:
                sandbox_status = 'probe_failed'
    return {'host': host, 'sandbox': sandbox_tools, 'sandbox_status': sandbox_status}
