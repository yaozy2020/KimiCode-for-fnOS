"""File layout shared by the fnpack staging step and the Kimi Code audits."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess


ROOT = Path(__file__).resolve().parents[1]
HOOKS = ('main', 'install_init', 'install_callback', 'upgrade_init', 'upgrade_callback',
         'uninstall_init', 'uninstall_callback', 'config_init', 'config_callback')
WIZARDS = ('install', 'upgrade', 'uninstall')
SHELL_PROGRAMS = {f'cmd/{name}' for name in (*HOOKS, 'kimi-code-managed', 'kimi-code-sandbox')}
SUPERVISOR = 'cmd/kimicode-supervisor'
EXECUTABLES = SHELL_PROGRAMS | {SUPERVISOR}

# Paths on the left are relative to the fnpack project. The Vue build supplies
# public assets, so the audit must compare them to source without recopying them.
INSTALL_FILES = {
    'manifest': 'app/manifest',
    'LICENSE': 'app/LICENSE.kimi-code',
    'ICON.PNG': 'app/ui/images/icon_64.png',
    'ICON_256.PNG': 'app/ui/images/icon_256.png',
    'config/privilege': 'app/config/privilege',
    'config/resource': 'app/config/resource',
    'app/ui/config': 'app/ui/config',
    **{path: path for path in sorted(SHELL_PROGRAMS)},
    **{f'cmd/{name}': f'cmd/{name}' for name in ('lifecycle', 'engine-store.py', 'runtime-environment.py', 'worktree-match.cjs')},
    **{f'wizard/{name}': f'wizard/{name}' for name in WIZARDS},
    **{f'app/ui/images/icon_{size}.png': f'app/ui/images/icon_{size}.png' for size in (64, 256)},
}
SOURCE_FILES = {
    **INSTALL_FILES,
    **{f'app/www/{name}': f'web/public/{name}' for name in (
        'licenses/QwenPaw.txt', 'kimi-icon.png', 'plugins/fnos/client.js', 'plugins/fnos/projects.js', 'plugins/fnos/manifest.json',
        'plugins/fnos/callback.html', 'plugins/fnos/callback.js')},
}
# Exact Acorn dependency from web/package-lock.json, relative to node_modules/acorn.
PARSER_FILES = {
    'cmd/acorn.cjs': ('dist/acorn.js', '840268a5cb67a29a8a1e69db9fd1ed42bcb21f0ba9946c23e557c108247960dc'),
    'cmd/acorn-LICENSE': ('LICENSE', '76a876cf886ff9be2a8b5e2e86514fed06223c8c9f0c1e9ee9606e93841e00b7'),
}
STAGE_FILES = set(SOURCE_FILES) | set(PARSER_FILES) | {
    SUPERVISOR, 'app/www/index.html', 'app/kimi-web/index.html', 'app/kimi-web/boot.js', 'app/kimi-web/favicon.ico',
}
# fnpack copies config into app.tgz while retaining the outer files.
APP_CONFIG_COPIES = {f'app/{path}': source for path, source in INSTALL_FILES.items() if path.startswith('config/')}
APP_FILES = {name for name in STAGE_FILES if name.startswith('app/')} | set(APP_CONFIG_COPIES)
OUTER_FILES = (STAGE_FILES - APP_FILES) | {'app.tgz'}


def file_mode(name):
    return 0o755 if name in EXECUTABLES else 0o644


def check_source_layout(root):
    # A new fnOS input must be explicitly reviewed before it is included.
    for folder in ('wizard', 'cmd', 'app/config'):
        for path in (root / folder).iterdir():
            if path.name.startswith('.') or path.name == '__pycache__':
                continue
            relative = path.relative_to(root).as_posix()
            if relative not in INSTALL_FILES.values():
                raise ValueError(f'{relative} 未登记在 FPK 打包清单中')


def check_index():
    paths = [INSTALL_FILES[name] for name in sorted(SHELL_PROGRAMS)]
    paths.extend(('scripts/build.sh', 'scripts/audit.sh', 'tools/resolve-fnpack.py'))
    index = subprocess.check_output(['git', 'ls-files', '-s', '--', *paths], cwd=ROOT, text=True)
    modes = {line.split('\t')[1]: line.split()[0] for line in index.splitlines()}
    for path in paths:
        if modes.get(path) != '100755':
            raise ValueError(f"{path} 应为 100755，当前为 {modes.get(path, '未跟踪')}")


def stage_files(stage, supervisor, acorn, www, kimi_web):
    stage.mkdir()
    sources = {name: ROOT / source for name, source in INSTALL_FILES.items()}
    sources.update({name: acorn / source for name, (source, _) in PARSER_FILES.items()})
    sources[SUPERVISOR] = supervisor
    for name, source in sources.items():
        target = stage / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target, follow_symlinks=False)
    for source, destination in ((www, 'app/www'), (kimi_web, 'app/kimi-web')):
        shutil.copytree(source, stage / destination, symlinks=True)
    # fnOS volumes can inherit a default ACL. Set exact modes on the copies only.
    for parent, directories, files in os.walk(stage):
        Path(parent).chmod(0o755)
        for name in directories + files:
            path = Path(parent) / name
            if path.is_symlink():
                raise ValueError(f'打包目录不能包含符号链接 {path.relative_to(stage)}')
        for name in files:
            path = Path(parent) / name
            path.chmod(file_mode(path.relative_to(stage).as_posix()))


def main():
    parser = argparse.ArgumentParser(description='准备 Kimi Code 的 fnpack 目录或检查 Git 执行位')
    commands = parser.add_subparsers(dest='command', required=True)
    commands.add_parser('check-index')
    stage = commands.add_parser('stage')
    for name in ('stage', 'supervisor', 'acorn', 'www', 'kimi_web'):
        stage.add_argument(name, type=Path)
    args = parser.parse_args()
    try:
        if args.command == 'check-index':
            check_index()
        else:
            stage_files(args.stage, args.supervisor, args.acorn, args.www, args.kimi_web)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'FPK 文件检查失败：{error}\n')


if __name__ == '__main__':
    main()
