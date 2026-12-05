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
        migration_check(root)


def migration_check(package):
    root = package / 'migration-case'
    root.mkdir()
    old = root / 'old-appdata'
    old.mkdir()
    (root / 'old').symlink_to(old, target_is_directory=True)
    for name in ['private', 'private/kimi', 'cache', 'snapshots']:
        (old / name).mkdir()
        (old / name).chmod(0o700)
    marker = old / 'private/kimi/sentinel'
    marker.write_text('legacy account/session sentinel')
    env = {'PATH': '/usr/bin:/bin', 'KIMICODE_TEST_ROOT': str(root),
           'TRIM_DATA_SHARE_PATHS': str(root / 'share')}

    def hook(name, expected=0):
        result = subprocess.run([str(package / 'cmd' / name)], env=env,
                                capture_output=True, text=True, timeout=40)
        assert result.returncode == expected, (name, result.returncode, result.stderr)

    hook('install_init')
    assert marker.read_text() == 'legacy account/session sentinel'
    assert not (root / 'new').exists(), 'pre-install must not migrate legacy data'
    (root / 'target').symlink_to(package / 'target', target_is_directory=True)
    (root / 'new').mkdir()
    (root / 'share').mkdir()
    # A recorded old service blocks migration until it has been stopped.
    (old / 'runtime').mkdir()
    (old / 'runtime/supervisor.pid').write_text('synthetic running record')
    hook('install_callback', expected=1)
    assert marker.exists() and not (root / 'new/private').exists()
    (old / 'runtime/supervisor.pid').unlink()
    hook('install_callback')
    migrated = root / 'new/private/kimi/sentinel'
    assert migrated.read_text() == 'legacy account/session sentinel' and not marker.exists()
    hook('install_callback')
    assert migrated.read_text() == 'legacy account/session sentinel', 'repeated callback must preserve migrated data'
    # If the old application creates new data after migration, fail without
    # overwriting either copy or pretending the second migration succeeded.
    (old / 'private').mkdir()
    (old / 'private/new-data').write_text('new legacy data')
    hook('install_callback', expected=1)
    assert migrated.read_text() == 'legacy account/session sentinel'
    assert (old / 'private/new-data').read_text() == 'new legacy data'
    print('Install phases passed: pre-install with absent platform paths, deferred migration, old-service guard, repeated callback and conflict preservation.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('fpk', type=Path)
    check(parser.parse_args().fpk.resolve())
