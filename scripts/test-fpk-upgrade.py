"""Rehearse an upgrade from a known signed package in an isolated fnOS layout."""
import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import tarfile
import tempfile
import time
from urllib.parse import urlsplit

import audit

SCRIPTS = Path(__file__).resolve().parent
ARCHIVED = {
    'd4090ff319559d6f83b82e86f3556935455b03699eb88eb81cb4ab7b94ff5131': ('1.3.2', '2.10.1'),
    '444cfdcdfe33e2eb20dee8614c1b5dcd7debb6771ba799c329827a03e3355bc2': ('1.3.1', '2.10.1'),
    '63f67b308b38c55b7ce1506dfa155388c6759479de53a006823bc785b0d28ee0': ('1.3.0', '2.10.1'),
    '4445bf1fef53377e2fff5fcb1da5faf8c0646c0b2c1b69bf045e37d852173d9c': ('1.2.9', '2.10.1'),
    '47fa5d7a43f96cbdb700887c816a34a86044c90d24ea7ace0b3ac0afd97bb3e6': ('1.2.8', '2.10.1'),
    '9af167143a6a5e4853eb082662db02b08d3bd46e68900284bb5392cb777d7c91': ('1.2.7', '2.10.1'),
    '15274b52d6f6fd11f1fcfc48dcb21f1f8d41b3509f7538c042fef3247eea7482': ('1.2.6', '2.10.1'),
    '28c05539559a9717bbc8d43b340fa58073af471287afc8f02e8ab74ba87fbce6': ('1.0.1', '2.9.1'),
    'ff9c9e6540d4c71042586425b223ebd88029898f5f892bfde31e907330cca65e': ('1.1.0', '2.10.0'),
    '039d4398395474d332d50015646ca79e9dd46b190ac0df1cae5a84613a28ad66': ('1.1.1', '2.10.0'),
    'a824cc13b833a54b681d3275f72397038a8d822841ae6557efa99d057bcf2730': ('1.2.0', '2.10.0'),
    '75522c8277510a5bac405d2f01b491f3161fd47aa8e2a669d3e3111877e3cb5e': ('1.2.1', '2.10.1'),
    'b74f0e8d934d51401a0a76ee9ac78eefdc5aadfccd44cf8089bf60eae413f9b2': ('1.2.2', '2.10.1'),
    'a37ea29ee661e69ee3887cde46fb73635c9a531b0bd65d0983da03cda8969a4e': ('1.2.3', '2.10.1'),
    'f958ee43148ece467c5ca7b705223b6f49f371731db6f0b4658f8b4dc00e5a1d': ('1.2.4', '2.10.1'),
    'e5f7a8f0a51b3b0309bb61cbf112b5028695478dd34ee4d94c47139b35d57e9b': ('1.2.5', '2.10.1'),
}


def verify(old, new, candidate):
    previous = ARCHIVED.get(hashlib.sha256(old.read_bytes()).hexdigest())
    if previous is None:
        versions = ', '.join(version for version, _ in ARCHIVED.values())
        raise SystemExit(f'Expected an archived signed kimicode x86 package ({versions})')
    old_version, engine_version = previous
    with tarfile.open(old) as package:
        _, members = audit.tar_entries(package)
        audit.verify_signature(package, members)
    env = os.environ.copy()
    if not candidate:
        env['FPK_SIGN'] = '1'
    subprocess.run(['bash', SCRIPTS / 'audit.sh', new], env=env, check=True)
    with tarfile.open(new) as package:
        # A manual APP upgrade supplies no install-time path. Check the target
        # wizards before exercising either package's callbacks.
        for name in ('wizard/install', 'wizard/upgrade'):
            audit.check_wizard(name, package.extractfile(name).read())
        info = audit.manifest_info(package.extractfile('manifest').read())
        version = info['version']
        if tuple(map(int, version.split('.'))) <= tuple(map(int, old_version.split('.'))):
            raise SystemExit('Target must be newer than the archived source package')
        signed = 'META-INF/signature.json' in package.getnames()
    print(f'{old_version} → {version} ({"signed" if signed else "unsigned candidate"}): {hashlib.sha256(new.read_bytes()).hexdigest()}', flush=True)
    return old_version, engine_version


def exercise(root, old, new, old_version, engine_version):
    engine = f'{engine_version}-o1-node'
    candidate = runpy.run_path(str(SCRIPTS / 'test-engine-candidate.py'))
    live, data, share = root / 'live', root / 'new', root / 'share'
    target = root / 'target'
    home = data / 'private/kimi'
    project = share / 'project'
    state = data / 'private/state.json'
    installed = data / 'private/engines' / engine
    previous_version = tuple(map(int, old_version.split('.')))
    env = {'PATH': '/usr/bin:/bin', 'HOME': str(root), 'KIMICODE_TEST_ROOT': str(root),
           'TRIM_DATA_SHARE_PATHS': str(share), 'KIMICODE_WEB_LISTEN': '127.0.0.1:0'}

    def hook(name, *args, expected=0, package_dir=live, **options):
        result = subprocess.run([package_dir / 'cmd' / name, *args], env=env | options,
                                capture_output=True, text=True, timeout=60)
        assert result.returncode == expected, (name, args, result.returncode, result.stderr[:200])
        return result

    def install(package, upgrade=False):
        live.mkdir()
        with tarfile.open(package) as outer:
            outer.extractall(live)
        if not upgrade:
            hook('install_init')
        target.mkdir()
        with tarfile.open(live / 'app.tgz') as inner:
            inner.extractall(target)
        if package == old:
            data.mkdir()
            share.mkdir()
        hook('upgrade_callback' if upgrade else 'install_callback')

    def check_session(existing=None, *, upgraded=False, manual=False, blocked=None):
        with candidate['server'](live, target, data_root=data) as origin:
            def call(path, body=None, expected=200):
                headers = {**candidate['HEADERS'], 'Origin': origin, 'Content-Type': 'application/json'}
                conn = http.client.HTTPConnection(urlsplit(origin).netloc, timeout=120)
                try:
                    conn.request('GET' if body is None else 'POST', '/app/kimicode' + path,
                                 None if body is None else json.dumps(body).encode(), headers)
                    response = conn.getresponse()
                    result = response.read()
                    assert response.status == expected, (path, response.status, expected)
                    if path == '/web/':
                        return result.decode()
                    return json.loads(result) if result else None
                finally:
                    conn.close()

            if existing is None:
                call('/api/engines/download', {'id': engine, 'download_source': 'npmmirror'})
                call('/api/engines/select', {'id': engine}, 204)
                call('/api/project', {'path': str(project)}, 204)
            assert call('/api/status')['kimi_version'] == engine_version
            if upgraded:
                engines = call('/api/engines')
                assert engines['current'] == engine
                item = next(item for item in engines['items'] if item['id'] == engine)
                assert item['runtime'] == 'node' and item.get('adaptation') == 'fnos-worktree-v1'
            assert call('/api/plugin/fnos/state')['paths'] == [str(project)]
            if blocked:
                def assert_blocked():
                    deadline = time.monotonic() + 20
                    while (status := call('/api/status'))['service'] == 'starting':
                        assert time.monotonic() < deadline
                        time.sleep(.1)
                    assert status['service'] == 'error' and blocked in status['error'], status['error']
                    assert call('/api/plugin/fnos/state')['instance'] is None
                assert_blocked()
                if blocked == '项目沙箱':
                    call('/api/service/startup', {'startup': 'manual'}, 204)
                    call('/api/service/start', {}, 202)
                    assert_blocked()
                    call('/api/service/startup', {'startup': 'follow'}, 204)
                else:
                    call('/api/service/start', {}, 403)
                return
            if upgraded:
                startup = call('/api/status')
                assert startup['startup'] == ('manual' if manual else 'follow'), startup['service']
                if manual:
                    assert startup['service'] == 'stopped'
                else:
                    assert startup['service'] in ('starting', 'running'), startup['service']
            # Follow mode first shipped in 1.2.1.
            follows = upgraded or (previous_version >= (1, 2, 1) and existing is not None)
            if not follows or manual:
                call('/api/service/start', {}, 202)
            deadline = time.monotonic() + 25
            while True:
                status = call('/api/status')['service']
                if status == 'running':
                    break
                assert status != 'error' and time.monotonic() < deadline, status
                time.sleep(.1)
            page = call('/web/')
            instance = re.search(r'name="fnos-instance" content="([a-f0-9-]+)"', page)[1]
            if upgraded or previous_version >= (1, 2, 7):
                assert call('/api/status')['web_source'] == 'npm'
                dist = next(p for p in (installed / 'package/web-dist', installed / 'package/dist-web') if p.is_dir())
                entry_js = re.search(r'src="/(assets/index-[\w-]+\.js)"', (dist / 'index.html').read_text())[1]
                assert f'/web/instance/{instance}/{entry_js}' in page and '/plugins/fnos/projects.js' in page
            else:
                assert '/plugins/fnos/projects.js' not in page
            api = f'/web/instance/{instance}/api/v1'
            assert call(api + '/meta')['data']['server_version'] == engine_version
            config = call(api + '/config')
            # Only 1.1.0 injected the obsolete search setting into 2.10.0.
            if not upgraded and old_version == '1.1.0':
                assert any('KIMI_CODE_GLOBAL_SEARCH' in item['message'] for item in config['data'].get('warnings', []))
            else:
                candidate['check_config_warnings'](config)
            workspace = next(w for w in call(api + '/workspaces')['data']['items'] if w['root'] == str(project))
            if existing is None:
                existing = call(api + '/sessions', {'workspace_id': workspace['id'], 'metadata': {'cwd': str(project)}})['data']['id']
            session = call(api + '/sessions/' + existing)['data']
            assert session['id'] == existing and session['environment_id'] == 'fnos'
            assert session['workspace_root'] == str(project)
            if upgraded:
                call('/api/service/startup', {'startup': 'follow' if manual else 'manual'}, 204)
                assert call('/api/status')['service'] == 'running'
            call('/api/service/stop', {}, 204)
            return existing

    install(old)
    (project / '.git').mkdir(parents=True)
    markers = [project / '.git/HEAD', project / 'project.txt', home / 'upgrade-sentinel']
    for marker in markers:
        marker.write_text('preserved')
    session_id = check_session()
    metadata = (installed / 'engine.json').read_bytes()
    entry = installed / 'package/dist/main.mjs'
    digest = hashlib.sha256(entry.read_bytes()).hexdigest()

    def check_installed_engine():
        assert (installed / 'engine.json').read_bytes() == metadata
        assert hashlib.sha256(entry.read_bytes()).hexdigest() == digest

    saved = state.read_bytes()
    snapshots = data / 'snapshots'
    snapshots.write_text('simulate unavailable snapshot directory')
    failure = hook('upgrade_init', expected=1)
    assert '私有目录' in failure.stderr and state.read_bytes() == saved
    snapshots.unlink()
    check_session(session_id)
    print('PASS failed snapshot aborts upgrade; old service can reopen the original session', flush=True)

    # fnOS 1.2.1300 runs the incoming upgrade_init against the old app data.
    # Keep the installed-hook route covered for earlier platform behavior.
    hook('upgrade_init')
    prior, = snapshots.glob('upgrade-*.tar.gz')
    with tarfile.open(prior) as backup:
        assert backup.extractfile('private/state.json').read() == state.read_bytes()
    incoming = root / 'incoming'
    with tarfile.open(new) as package:
        for name in ('cmd/upgrade_init', 'cmd/lifecycle', 'cmd/kimicode-supervisor'):
            package.extract(name, incoming)
    legacy = data / 'private/binding-migration-backup-20261216-162500'
    legacy.mkdir()
    (legacy / 'original').write_bytes(b'prior backup')
    hook('main', 'start')
    try:
        tools = root / 'preflight-tools'
        tools.mkdir()
        (tools / 'du').write_text('#!/bin/sh\nexit 1\n')
        (tools / 'du').chmod(0o700)
        failed = hook('upgrade_init', package_dir=incoming, expected=1, PATH=f"{tools}:{env['PATH']}")
        assert '无法读取待备份的应用数据' in failed.stderr
        hook('main', 'status')
        assert list(snapshots.glob('upgrade-*.tar.gz')) == [prior]
        hook('upgrade_init', package_dir=incoming)
        hook('main', 'status', expected=3)
    finally:
        hook('main', 'stop')
    assert prior.is_file()
    snapshot, = set(snapshots.glob('upgrade-*.tar.gz')) - {prior}
    assert snapshot.name.endswith('.config.tar.gz')
    with tarfile.open(snapshot) as backup:
        assert all(name in ('private/state.json', 'private/kimi/config.toml', 'private/kimi/credentials')
                   or name.startswith('private/kimi/credentials/') for name in backup.getnames())
        # Restore only settings onto the original isolated data layout. The
        # session is reopened below, with the same engine and project files.
        for setting in (state, home / 'config.toml'):
            if not setting.exists():
                continue
            original = setting.read_bytes()
            setting.write_bytes(b'simulated interrupted write')
            setting.write_bytes(backup.extractfile(str(setting.relative_to(data))).read())
            assert setting.read_bytes() == original
        assert 'private/kimi/upgrade-sentinel' not in backup.getnames()
        assert f'private/engines/{engine}/engine.json' not in backup.getnames()
        assert f'private/{legacy.name}' not in backup.getnames()
    print(f'PASS settings restored from {snapshot.stat().st_size} bytes; previous archive {prior.stat().st_size} bytes retained', flush=True)
    assert (legacy / 'original').read_bytes() == b'prior backup'
    print('PASS incoming upgrade_init: failed preflight retains live supervisor, dated migration backup stays in place', flush=True)
    # The new callback must also recover partial archives from older attempts,
    # without touching the valid backup.
    stale = snapshots / '.upgrade-20200101T000000Z.fixtureA'
    stale.write_bytes(b'interrupted')
    stale.chmod(0o600)
    target.rename(live / 'target')
    live.rename(root / 'previous')
    before_upgrade = state.read_bytes()
    install(new, upgrade=True)
    assert state.read_bytes() == before_upgrade, 'no-input upgrade must preserve state'
    assert not stale.exists() and snapshot.is_file()
    if old_version == '1.2.0':
        original_project = project.rename(project.with_name('original-project'))
        project.mkdir()
        try:
            check_session(session_id, upgraded=True, blocked='授权')
        finally:
            project.rmdir()
            original_project.rename(project)
        sandbox = live / 'cmd/kimi-code-sandbox'
        original_sandbox = sandbox.rename(sandbox.with_name('saved-sandbox'))
        try:
            sandbox.write_text('#!/bin/sh\nexit 1\n')
            sandbox.chmod(0o755)
            check_session(session_id, upgraded=True, blocked='项目沙箱')
        finally:
            original_sandbox.replace(sandbox)
        print('PASS replaced project and failed sandbox probe block both automatic and manual startup')
    check_session(session_id, upgraded=True)
    check_installed_engine()
    assert all(marker.read_text() == 'preserved' for marker in markers)
    print('PASS actual FPK replacement: snapshot, saved selection, project, .git and session', flush=True)

    hook('uninstall_init', wizard_keep_data='keep')
    hook('uninstall_callback', wizard_keep_data='keep')
    target.rename(live / 'target')
    live.rename(root / 'uninstalled')
    install(new)
    check_session(session_id, upgraded=True, manual=True)
    check_session(session_id, upgraded=True)
    print('PASS automatic startup after upgrade, persisted manual startup after reinstall, follow mode restored')
    check_installed_engine()
    assert snapshot.is_file() and all(marker.read_text() == 'preserved' for marker in markers)
    print('PASS keep-data reinstall: snapshot retained and same session reopened; simulated fnOS layout only')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous', type=Path)
    parser.add_argument('target', type=Path)
    parser.add_argument('--candidate', action='store_true', help='allow an unsigned target for local rehearsal only')
    args = parser.parse_args()
    if not __debug__:
        raise SystemExit('Acceptance tests require assertions')
    old_version, engine_version = verify(args.previous, args.target, args.candidate)
    with tempfile.TemporaryDirectory(prefix='upgrade-', dir=SCRIPTS / 'out') as folder:
        exercise(Path(folder), args.previous, args.target, old_version, engine_version)


if __name__ == '__main__':
    main()
