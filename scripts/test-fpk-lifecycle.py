"""Exercise the real FPK callbacks in an isolated layout, without fnOS deployment."""
import argparse
import json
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
            # Neither an empty APP submission nor stale 1.2.1 fields should grant a project.
            for name in ('install', 'upgrade'):
                steps = json.loads((root / 'wizard' / name).read_text())
                assert all(item['type'] == 'tips' and 'field' not in item
                           for step in steps for item in step['items']), name
            state_file = data / 'private/state.json'
            stale_input = {'wizard_project_path': str(project.parent), 'KIMICODE_DEV_TCP': '127.0.0.1:0'}
            hook('install_callback')
            hook('install_callback', extra=stale_input)
            assert not state_file.exists(), 'installation must not grant projects before explicit authorization'
            print('PASS both packaged wizards accept no-input upgrades; stale install fields ignored')
            assert not (share / '.private').exists(), 'new private files must never be placed in data-share'
            hook('main', 'status', expected=3)
            for invalid in ('/tmp', '/var/tmp', str(share), str(data)):
                hook('main', 'start', expected=1, extra={'TRIM_PKGTMP': invalid})
            (root / 'tmp').symlink_to(share)
            hook('main', 'start', expected=1)
            (root / 'tmp').unlink()
            hook('main', 'start', extra={'TRIM_PKGTMP': str(root / 'tmp')})
            scratch = root / 'tmp/sandbox'
            assert scratch.is_dir() and scratch.stat().st_mode & 0o777 == 0o700
            assert not (share / 'sandbox').exists()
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
            config = marker.parent / 'config.toml'
            config.write_text('# keep config')
            config.chmod(0o600)
            hook('main', 'start')
            hook('main', 'backup', expected=1)
            hook('main', 'status')
            hook('main', 'stop')
            hook('main', 'backup')
            manual, = (data / 'snapshots').glob('manual-*.tar.gz')
            with tarfile.open(manual) as snapshot:
                assert snapshot.extractfile('private/kimi/sentinel').read() == b'keep account and session data'
            hook('upgrade_init')
            hook('main', 'status', expected=3)
            settings, = (data / 'snapshots').glob('upgrade-*.config.tar.gz')
            snapshots = [manual, settings]
            with tarfile.open(settings) as snapshot:
                assert snapshot.extractfile('private/kimi/config.toml').read() == b'# keep config'
                assert 'private/kimi/sentinel' not in snapshot.getnames()
            print('PASS offline manual backup includes session data; routine upgrade only saves settings')
            before = state_file.read_bytes() if state_file.exists() else None
            hook('upgrade_callback')
            hook('upgrade_callback', extra=stale_input)
            assert (state_file.read_bytes() if state_file.exists() else None) == before
            assert marker.read_text() == 'keep account and session data'
            # A subsequent upgrade runs this FPK's own upgrade_init. A stale
            # partial archive must be removed even if preflight still fails.
            stale = data / 'snapshots/.upgrade-20200101T000000Z.fixtureA'
            stale.write_bytes(b'interrupted')
            stale.chmod(0o600)
            tools = root / 'snapshot-test-tools'
            tools.mkdir()
            (tools / 'df').write_text('#!/bin/sh\n[ "$4" = "$HOME/new/snapshots" ] || exit 1\nprintf "Avail\\n 1\\n"\n')
            (tools / 'tar').write_text('#!/bin/sh\ntouch "$HOME/tar-started"\nexit 1\n')
            for tool in tools.iterdir():
                tool.chmod(0o700)
            log = root / 'upgrade.log'
            log.touch()
            hook('upgrade_init', expected=1, extra={'PATH': f"{tools}:{env['PATH']}", 'TRIM_TEMP_LOGFILE': str(log)})
            assert '升级快照空间不足' in log.read_text() and not (root / 'tar-started').exists()
            assert not stale.exists() and set((data / 'snapshots').iterdir()) == set(snapshots)
            assert marker.read_text() == 'keep account and session data'
            print('PASS packaged upgrade: stale temporary removed, low space reported before tar, complete backup preserved')
            # A post-write verification failure must never rotate a known-good
            # archive or publish the temporary file as a completed snapshot.
            (tools / 'df').unlink()
            (tools / 'tar').write_text('#!/bin/sh\nif [ "$1" = --list ]; then exit 1; fi\nexec /usr/bin/tar "$@"\n')
            hook('upgrade_init', expected=1, extra={'PATH': f"{tools}:{env['PATH']}"})
            assert set((data / 'snapshots').iterdir()) == set(snapshots)
            assert config.read_text() == '# keep config'
            # Stage legacy data in this disposable installation and exercise
            # the complete migration through the packaged supervisor.
            previous = state_file.read_bytes() if state_file.exists() else None
            selected = '2.7.3-r1'
            staged = data / 'private/engine-homes' / selected
            staged.mkdir(parents=True)
            staged.chmod(0o700)
            (staged / 'sentinel').write_text('selected home')
            staged_config = staged / 'config.toml'
            staged_config.write_text('# selected home config')
            staged_config.chmod(0o600)
            state_file.write_text(json.dumps({'engine': selected, 'startup': 'manual'}))
            state_file.chmod(0o600)
            hook('upgrade_init')
            complete, = set((data / 'snapshots').iterdir()) - set(snapshots)
            assert complete.name.startswith('upgrade-') and not complete.name.endswith('.config.tar.gz')
            with tarfile.open(complete) as snapshot:
                assert snapshot.extractfile('private/kimi/sentinel').read() == b'keep account and session data'
                assert snapshot.extractfile(f'private/engine-homes/{selected}/sentinel').read() == b'selected home'
                assert snapshot.extractfile('private/kimi/config.toml').read() == b'# keep config'
                assert snapshot.extractfile(f'private/engine-homes/{selected}/config.toml').read() == b'# selected home config'
            hook('upgrade_callback')
            hook('main', 'start')
            hook('main', 'stop')
            assert marker.read_text() == 'selected home' and not staged.exists()
            assert (data / 'private/kimi-backup-1/sentinel').read_text() == 'keep account and session data'
            assert config.read_text() == '# selected home config' and config.stat().st_mode & 0o777 == 0o600
            assert (data / 'private/kimi-backup-1/config.toml').read_text() == '# keep config'
            hook('upgrade_init')
            new_settings, = set((data / 'snapshots').iterdir()) - set(snapshots) - {complete}
            assert new_settings.name.endswith('.config.tar.gz') and complete.is_file() and manual.is_file()
            for o2_engine in ('2.11.0-o2-node', '2.11.0-o2-node-basic'):
                assert not (data / 'private/engine-homes' / o2_engine).exists()
                state_file.write_text(json.dumps({'engine': o2_engine, 'startup': 'manual'}))
                before_o2 = set((data / 'snapshots').iterdir())
                hook('upgrade_init')
                added = set((data / 'snapshots').iterdir()) - before_o2
                o2_snapshot, = added
                assert o2_snapshot.name.endswith('.config.tar.gz'), o2_snapshot.name
                with tarfile.open(o2_snapshot) as backup:
                    assert 'private/kimi/config.toml' in backup.getnames()
                    assert 'private/kimi/sentinel' not in backup.getnames()
                    assert backup.extractfile('private/kimi/config.toml').read() == b'# selected home config'
                o2_snapshot.unlink()
            state_file.write_text(json.dumps({'engine': selected, 'startup': 'manual'}))
            # Restore the original fixture and continue exercising uninstall.
            marker.parent.rename(staged)
            (data / 'private/kimi-backup-1').rename(marker.parent)
            if previous is None:
                state_file.unlink()
            else:
                state_file.write_bytes(previous)
            assert marker.read_text() == 'keep account and session data'
            assert config.read_text() == '# keep config' and config.stat().st_mode & 0o777 == 0o600
            assert not (data / 'private/kimi-backup-1').exists()
            print('PASS failed archive verification, full snapshot before migration, settings only after migration')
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
