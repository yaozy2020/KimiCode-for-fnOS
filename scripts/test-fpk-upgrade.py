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
    '28c05539559a9717bbc8d43b340fa58073af471287afc8f02e8ab74ba87fbce6': ('1.0.1', '2.9.1'),
    'ff9c9e6540d4c71042586425b223ebd88029898f5f892bfde31e907330cca65e': ('1.1.0', '2.10.0'),
}


def verify(old, new, candidate):
    previous = ARCHIVED.get(hashlib.sha256(old.read_bytes()).hexdigest())
    if previous is None:
        raise SystemExit('Expected an archived signed kimicode 1.0.1 or 1.1.0 x86 package')
    old_version, engine_version = previous
    with tarfile.open(old) as package:
        _, members = audit.tar_entries(package)
        audit.verify_signature(package, members)
    env = os.environ.copy()
    if not candidate:
        env['FPK_SIGN'] = '1'
    subprocess.run(['bash', SCRIPTS / 'audit.sh', new], env=env, check=True)
    with tarfile.open(new) as package:
        info = audit.manifest_info(package.extractfile('manifest').read())
        version = info['version']
        if tuple(map(int, version.split('.'))) <= tuple(map(int, old_version.split('.'))):
            raise SystemExit('Target must be newer than the archived source package')
        signed = 'META-INF/signature.json' in package.getnames()
    print(f'{old_version} → {version} ({"signed" if signed else "unsigned candidate"}): {hashlib.sha256(new.read_bytes()).hexdigest()}', flush=True)
    return engine_version


def exercise(root, old, new, engine_version):
    engine = f'{engine_version}-o1-node'
    candidate = runpy.run_path(str(SCRIPTS / 'test-engine-candidate.py'))
    live, data, share = root / 'live', root / 'new', root / 'share'
    target = root / 'target'
    home = data / 'private/kimi'
    project = share / 'project'
    state = data / 'private/state.json'
    env = {'PATH': '/usr/bin:/bin', 'HOME': str(root), 'KIMICODE_TEST_ROOT': str(root),
           'TRIM_DATA_SHARE_PATHS': str(share), 'KIMICODE_WEB_LISTEN': '127.0.0.1:0'}

    def hook(name, *args, expected=0, **options):
        result = subprocess.run([live / 'cmd' / name, *args], env=env | options,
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

    def check_session(existing=None, *, upgraded=False):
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
            assert call('/api/plugin/fnos/state')['paths'] == [str(project)]
            call('/api/service/start', {}, 202)
            deadline = time.monotonic() + 20
            while True:
                status = call('/api/status')['service']
                if status == 'running':
                    break
                assert status != 'error' and time.monotonic() < deadline, status
                time.sleep(.1)
            instance = re.search(r'name="fnos-instance" content="([a-f0-9-]+)"', call('/web/'))[1]
            api = f'/web/instance/{instance}/api/v1'
            assert call(api + '/meta')['data']['server_version'] == engine_version
            config = call(api + '/config')
            if not upgraded and engine_version == '2.10.0':
                assert any('KIMI_CODE_GLOBAL_SEARCH' in item['message'] for item in config['data'].get('warnings', []))
            else:
                candidate['check_config_warnings'](config)
            workspace = next(w for w in call(api + '/workspaces')['data']['items'] if w['root'] == str(project))
            if existing is None:
                existing = call(api + '/sessions', {'workspace_id': workspace['id'], 'metadata': {'cwd': str(project)}})['data']['id']
            session = call(api + '/sessions/' + existing)['data']
            assert session['id'] == existing and session['environment_id'] == 'fnos'
            assert session['workspace_root'] == str(project)
            call('/api/service/stop', {}, 204)
            return existing

    install(old)
    (project / '.git').mkdir(parents=True)
    markers = [project / '.git/HEAD', project / 'project.txt', home / 'upgrade-sentinel']
    for marker in markers:
        marker.write_text('preserved')
    session_id = check_session()
    saved = state.read_bytes()
    snapshots = data / 'snapshots'
    snapshots.write_text('simulate unavailable snapshot directory')
    failure = hook('upgrade_init', expected=1)
    assert '私有目录' in failure.stderr and state.read_bytes() == saved
    snapshots.unlink()
    check_session(session_id)
    print('PASS failed snapshot aborts upgrade; old service can reopen the original session', flush=True)

    hook('main', 'start')
    try:
        hook('upgrade_init')
        hook('main', 'status', expected=3)
    finally:
        hook('main', 'stop')
    snapshot, = snapshots.glob('upgrade-*.tar.gz')
    with tarfile.open(snapshot) as backup:
        assert backup.extractfile('private/state.json').read() == state.read_bytes()
        assert backup.extractfile('private/kimi/upgrade-sentinel').read() == b'preserved'
        assert backup.getmember(f'private/engines/{engine}/engine.json').isfile()
    target.rename(live / 'target')
    live.rename(root / 'previous')
    install(new, upgrade=True)
    check_session(session_id, upgraded=True)
    assert all(marker.read_text() == 'preserved' for marker in markers)
    print('PASS actual FPK replacement: snapshot, saved selection, project, .git and session', flush=True)

    hook('uninstall_init', wizard_keep_data='keep')
    hook('uninstall_callback', wizard_keep_data='keep')
    target.rename(live / 'target')
    live.rename(root / 'uninstalled')
    install(new)
    check_session(session_id, upgraded=True)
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
    engine_version = verify(args.previous, args.target, args.candidate)
    with tempfile.TemporaryDirectory(prefix='upgrade-', dir=SCRIPTS / 'out') as folder:
        exercise(Path(folder), args.previous, args.target, engine_version)


if __name__ == '__main__':
    main()
