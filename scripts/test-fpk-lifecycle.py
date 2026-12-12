"""Exercise the real FPK callbacks in an isolated layout, without fnOS deployment."""
import argparse
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def check(fpk):
    subprocess.run(['bash', str(ROOT / 'scripts/audit.sh'), str(fpk)], check=True)
    with tempfile.TemporaryDirectory(dir=ROOT / 'scripts/out', prefix='lifecycle-') as directory:
        root = Path(directory)
        target = root / 'target'
        with tarfile.open(fpk) as archive:
            archive.extractall(root)
        data, share = root / 'new', root / 'share'
        project = share / 'project/.git'
        env = {'PATH': '/usr/bin:/bin', 'HOME': str(root), 'KIMICODE_TEST_ROOT': str(root),
               'TRIM_DATA_SHARE_PATHS': str(share), 'KIMICODE_WEB_LISTEN': '127.0.0.1:0'}

        def hook(name, *args, expected=0, extra=None):
            result = subprocess.run([str(root / 'cmd' / name), *args],
                                    env={**env, **(extra or {})}, capture_output=True, text=True, timeout=40)
            assert result.returncode == expected, (name, args, result.returncode, result.stderr)

        try:
            hook('install_init')
            hook('install_init')
            assert not data.exists() and not target.exists() and not share.exists(), 'pre-install must not require or create platform paths'
            # Simulate the platform applying app files and allocating resources
            # only after install_init has returned successfully.
            target.mkdir()
            with tarfile.open(root / 'app.tgz') as archive:
                archive.extractall(target)
            data.mkdir()
            share.mkdir()
            share.chmod(0o770)
            project.mkdir(parents=True)
            (project / 'HEAD').write_text('keep project')
            hook('install_callback')
            hook('install_callback')
            assert not (share / '.private').exists(), 'new private files must never be placed in data-share'
            hook('main', 'status', expected=3)
            hook('main', 'start')
            hook('main', 'start')
            hook('main', 'status')
            hook('main', 'invalid', expected=1)
            # 进程记录失效（机器重启、旧版本格式不同）时也必须按程序身份回收旧进程，
            # 否则升级会把旧 supervisor 留成孤儿进程，并和新的会话争用同一份 home。
            hook('main', 'start')
            pid_files = list(data.rglob('supervisor.pid'))
            assert pid_files, 'supervisor 进程记录应存在'
            for pid_file in pid_files:
                pid_file.write_text('00000000-0000-0000-0000-000000000000 99999999 1 0:0\n')
            hook('main', 'stop')
            # 只检查本用例自己的 supervisor，不能误伤正在运行的正式服务。
            packaged = str(root / 'cmd/kimicode-supervisor')
            leftover = []
            for entry in Path('/proc').glob('[0-9]*'):
                try:
                    cmdline = (entry / 'cmdline').read_bytes().decode(errors='replace')
                except OSError:
                    continue
                if cmdline.startswith(packaged):
                    leftover.append(entry.name)
            assert not leftover, f'旧进程未被回收: {leftover}'
            marker = data / 'private/kimi/sentinel'
            marker.write_text('keep account and session data')
            hook('upgrade_init')
            hook('main', 'status', expected=3)
            snapshots = list((data / 'snapshots').glob('*.tar.gz'))
            assert snapshots, 'upgrade must save a recoverable private-data snapshot'
            with tarfile.open(snapshots[0]) as snapshot:
                assert snapshot.extractfile('private/kimi/sentinel').read() == b'keep account and session data'
            hook('upgrade_callback')
            assert marker.read_text() == 'keep account and session data'
            hook('config_init')
            hook('config_callback')
            hook('main', 'start')
            hook('uninstall_init', extra={'wizard_keep_data': 'keep'})
            hook('main', 'status', expected=3)
            hook('uninstall_callback', extra={'wizard_keep_data': 'keep'})
            assert marker.read_text() == 'keep account and session data'
            # Production deletion must still fail outside the validated fnOS
            # appdata root. Do not relax that guard for this simulated layout.
            hook('uninstall_init', expected=1, extra={'wizard_keep_data': 'remove'})
            assert marker.exists()
            hook('uninstall_callback', extra={'wizard_keep_data': 'remove', 'TRIM_PKGVAR': '/nonexistent/removed'})
            assert (project / 'HEAD').read_text() == 'keep project'
            assert share.stat().st_mode & 0o777 == 0o770
            print('Packaged callbacks passed: install/idempotence, start/stop/status 0/3, invalid action 1, upgrade snapshot, retained data, shared ACL preservation and deletion path guard.')
            print('This is an isolated callback check; real fnOS installation, ACL grants and successful private-data removal are not simulated as passing.')
        finally:
            if data.exists():
                hook('main', 'stop')
        package_identity_check(root)


def package_identity_check(package):
    root = package / 'identity-case'
    root.mkdir()
    foreign = root / 'foreign-appdata'
    (foreign / 'private').mkdir(parents=True)
    sentinel = foreign / 'private/data'
    sentinel.write_text('separate package data')
    (root / 'old').symlink_to(foreign, target_is_directory=True)
    env = {'PATH': '/usr/bin:/bin', 'TRIM_APPNAME': 'kimicode', 'KIMICODE_TEST_ROOT': str(root),
           'TRIM_DATA_SHARE_PATHS': str(root / 'share')}

    def hook(name, expected=0, **extra):
        result = subprocess.run([str(package / 'cmd' / name)], env=env | extra,
                                capture_output=True, text=True, timeout=40)
        assert result.returncode == expected, (name, result.returncode, result.stderr)
        return result

    hook('install_init')
    assert not (root / 'new').exists(), 'pre-install must not create platform paths'
    (root / 'target').symlink_to(package / 'target', target_is_directory=True)
    data = root / 'new'
    data.mkdir()
    (root / 'share').mkdir()
    assert '应用名称无效' in hook('install_callback', 1, TRIM_APPNAME='kimicode-fnos').stderr
    marker = data / '.kimicode-fnos-migrated'
    marker.touch()
    assert '私有数据曾迁出' in hook('install_callback', 1).stderr
    assert not (data / 'private').exists()
    marker.unlink()
    hook('install_callback')
    saved = data / 'private/kimi/sentinel'
    saved.write_text('data of kimicode')
    hook('install_callback')
    assert saved.read_text() == 'data of kimicode'
    assert sentinel.read_text() == 'separate package data'
    print('Packaged identity checks passed: foreign identity rejected, migrated-out data guarded, existing and separate package data retained.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('fpk', type=Path)
    check(parser.parse_args().fpk.resolve())
