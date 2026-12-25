"""Exercise a fixed stable release with the packaged Web and a disposable home.

Only reproducible core protocol failures are actionable. Network, build,
runner and unexpected test errors must never produce an adaptation issue.
"""
import argparse
from contextlib import closing, contextmanager
import http.client
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import time
from urllib.parse import urlsplit

BASE = Path(__file__).resolve().parents[1]
OUT = BASE / 'scripts/out'
VERSION = re.compile(r'(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}')
SELECT = '/api/engines/select'
DOWNLOAD = '/api/engines/download'


class Incompatible(Exception):
    """A specific contract failed, as opposed to an inconclusive run."""


def core(condition, reason):
    if not condition:
        raise Incompatible(reason)


def classify_error(path, status, body):
    if status == 503 and path == DOWNLOAD and b'[adaptation_unsupported]' in body:
        raise Incompatible('npm-binding')
    if status == 503 and path == SELECT:
        for message, reason in [('目标版本未通过 fnos 会话', 'session-precheck'),
                                ('无法核对目标版本的会话列表', 'list-precheck'),
                                ('目标工作台连接核验失败', 'socket-precheck')]:
            if message.encode() in body:
                raise Incompatible(reason)
    if '/api/v1/' in path and status in (400, 403, 404, 405, 422):
        # Do not compare instance IDs or session IDs between disposable runs.
        endpoint = path.rsplit('/', 1)[-1]
        if endpoint not in ('meta', 'config', 'workspaces', 'sessions', 'environment', 'profile', 'compat.txt:download'):
            endpoint = 'session-detail'
        raise Incompatible(f'api-{endpoint}-{status}')
    # Only fixed labels from the installer may appear in logs.
    label = re.search(rb'\[([a-z_]{1,40})\]', body) if path == DOWNLOAD else None
    raise RuntimeError(f'Unexpected HTTP {status} ({label[1].decode() if label else "unclassified"})')


def client(origin):
    def request(path, body=None, *, expected=200, raw=False):
        headers = {**candidate.HEADERS, 'Origin': origin, 'Content-Type': 'application/json'}
        with closing(http.client.HTTPConnection(urlsplit(origin).netloc, timeout=300)) as conn:
            data = None if body is None else json.dumps(body).encode()
            conn.request('GET' if data is None else 'POST', '/app/kimicode' + path, data, headers)
            response = conn.getresponse()
            reply = response.read()
        if response.status != expected:
            classify_error(path, response.status, reply)
        return reply if raw or not reply else json.loads(reply)
    return request


def install(request, version, source):
    runtime = 'node'
    suffix = 'o2-node' if version == '2.11.0' and runtime == 'node' else f'o1-{runtime}'
    engine = f'{version}-{suffix}'
    before = request('/api/engines')['current']
    item = request(DOWNLOAD, {'id': engine, 'download_source': source})
    assert item['version'] == version and item['runtime'] == runtime and item['download_source'] == source
    assert item['source'] == 'official' and request('/api/engines')['current'] == before
    if tuple(map(int, version.split('.'))) < (2, 9, 0):
        assert item['id'] == engine and 'adaptation' not in item
    elif item['id'] == engine + '-basic':
        assert 'adaptation' not in item
    else:
        assert item['id'] == engine and item.get('adaptation') == 'fnos-worktree-v1'
    return item


def check_format_change(root, npm, basic):
    # Basic entries already include the required session contract. Reapply
    # only the optional Worktree stage to a reformatted in-memory copy.
    spec = importlib.util.spec_from_file_location('store', root / 'cmd/engine-store.py')
    store = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(store)
    node = store.node_program()
    engines = root / 'private/engines'
    original = (engines / basic['id'] / 'package/dist/main.mjs').read_bytes()
    [[(start, _)]] = store.syntax_matches(original, [('block', store.BUSY_CHECK, None)], node)
    assert original[start:start + 2] == b'if'
    changed = original[:start + 2] + b'  /* format */\n' + original[start + 2:]
    patched, marker, identity = store.prepare_worktree_source(changed, npm['version'], npm['id'], node)
    assert marker == 'fnos-worktree-v1' and identity == npm['id']
    assert patched == (engines / npm['id'] / 'package/dist/main.mjs').read_bytes()
    print('Whitespace and comment changes preserved the exact Worktree output', flush=True)


def simulate_layout_change(root, request, version, source):
    # Test only. Change what the unpacked installer expects, leaving the FPK,
    # package bytes, official hashes and verification path untouched.
    helper = root / 'cmd/engine-store.py'
    original = helper.read_text()
    anchor = 'WORKTREE_RELOCATION = ['
    assert original.count(anchor) == 1
    try:
        helper.write_text(original.replace(anchor, anchor + "\n    ('block', 'this.missingOptionalTestAnchor();', 'void 0;'),"))
        item = install(request, version, source)
    finally:
        helper.write_text(original)
    basic_id = f'{version}-o2-node-basic' if version == '2.11.0' else f'{version}-o1-node-basic'
    assert item['id'] == basic_id
    ids = {row['id'] for row in request('/api/engines')['items']}
    assert {item['id'], item['id'].removesuffix('-basic')} <= ids
    request(DOWNLOAD, {'id': item['id'], 'download_source': source}, expected=400)
    return item


def confirm_in_browser(origin, browser, request, target, before):
    page = browser.new_page(viewport={'width': 390, 'height': 844}, extra_http_headers=candidate.HEADERS)
    try:
        page.goto(origin + '/app/kimicode/#configuration')
        row = page.locator('.engine-row').filter(has=page.get_by_text(target, exact=True))
        row.get_by_text('基础模式 · 无 Worktree', exact=True).wait_for()
        dialog = page.get_by_role('dialog', name='切换到基础模式')
        for confirm in (False, True):
            row.get_by_role('button', name='切换到此版本').click()
            dialog.wait_for(timeout=60000)
            assert '1 个相关会话' in dialog.inner_text() and target in dialog.inner_text()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
            if not confirm:
                dialog.get_by_role('button', name='保留当前版本').click()
                dialog.wait_for(state='hidden')
                assert request('/api/engines')['current'] == before
            else:
                with page.expect_response(lambda r: r.url.endswith(SELECT), timeout=60000) as response:
                    dialog.get_by_role('button', name='仍然切换').click()
                assert response.value.status == 204
                row.get_by_text('使用中', exact=True).wait_for()
    finally:
        page.close()


def select(root, request, target, *, impact=False, ui=None):
    before = request('/api/engines')['current']
    choice = {'id': target}
    if impact:
        for extra in ({}, {'confirm_worktree_loss': 2}):
            reply = request(SELECT, choice | extra, expected=409)
            assert reply['code'] == 'worktree_confirmation_required' and reply['affected_sessions'] == 1
            assert request('/api/engines')['current'] == before
        choice['confirm_worktree_loss'] = 1
    if impact and ui:
        confirm_in_browser(*ui, request, target, before)
    else:
        request(SELECT, choice, expected=204)
    assert request('/api/engines')['current'] == target
    for pattern in ('.home-copy-*', '.probe-project-*'):
        assert not list((root / 'private').glob(pattern))


@contextmanager
def service(request, item):
    request('/api/service/start', {}, expected=202)
    try:
        deadline = time.monotonic() + 30
        while True:
            state = request('/api/status')['service']
            if state == 'running':
                break
            if state == 'error' or time.monotonic() > deadline:
                raise RuntimeError('engine startup failed')
            time.sleep(.15)
        html = request('/web/', raw=True).decode()
        instance = re.search(r'name="fnos-instance" content="([a-f0-9-]+)"', html)[1]
        api = f'/web/instance/{instance}/api/v1'
        core(request(api + '/meta')['data'].get('server_version') == item['version'], 'version')
        candidate.check_config_warnings(request(api + '/config'))
        yield api
    finally:
        request('/api/service/stop', {}, expected=204)


def session_body(request, api, project):
    spaces = request(api + '/workspaces')['data']['items']
    workspace = next((w['id'] for w in spaces if w.get('root') == str(project)), None)
    core(bool(workspace), 'workspace')
    return {'workspace_id': workspace, 'metadata': {'cwd': str(project)}}


def ordinary(request, api, project, sid=None):
    if not sid:
        result = request(api + '/sessions', session_body(request, api, project))
        core(result.get('code') == 0, 'create-session')
        sid = result['data']['id']
    path = api + '/sessions/' + sid
    session = request(path)['data']
    core(session.get('environment_id') == 'fnos' and session.get('workspace_root') == str(project)
         and session.get('environment_cwd') == str(project), 'session-binding')
    core(request(path + '/environment')['data'].get('cwd') == str(project), 'environment')
    core(request(path + '/profile', {})['data']['agent'].get('permission_mode') == 'manual', 'approval')
    core(request(path + '/fs/compat.txt:download', raw=True) == b'preserve', 'file')
    return sid


def worktree(request, api, project, sid=None, *, denied=False):
    if not sid:
        body = session_body(request, api, project)
        body['worktree'] = {'source_branch': 'main', 'include_local_changes': False}
        reply = request(api + '/sessions', body, expected=403 if denied else 200)
        if denied:
            return
        assert reply['code'] == 0
        sid = reply['data']['id']
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        row = request(api + '/sessions/' + sid)['data']
        state = row['worktree']['setup']['status']
        if state == 'ready':
            directory = Path(row['worktree']['path'])
            assert row['environment_id'] == 'fnos' and row['workspace_root'] == str(project)
            assert row['environment_cwd'] == str(directory) and directory.is_dir()
            assert directory.resolve().is_relative_to(project.parent / 'private/kimi/worktrees')
            return sid, directory
        assert state not in ('failed', 'stopped')
        time.sleep(.15)
    raise RuntimeError('Worktree setup timed out')


def check_package_web(root, request, item, api):
    package = root / 'private/engines' / item['id'] / 'package'
    dist = next((p for p in (package / 'web-dist', package / 'dist-web') if p.is_dir()), None)
    core(dist is not None and request('/api/status')['web_source'] == 'npm', 'npm-web-layout')
    index = (dist / 'index.html').read_text()
    entry = re.search(r'src="/(assets/index-[\w-]+\.js)"', index)[1]
    base = api.removesuffix('/api/v1')
    html = request('/web/', raw=True).decode()
    assert f'src="/app/kimicode{base}/{entry}"' in html and '/plugins/fnos/projects.js' in html
    module = request(base + '/' + entry, raw=True)
    assert module.split(b'\n', 1)[1] == (dist / entry).read_bytes()
    assert b'../_fnos.js' in module.split(b'\n', 1)[0]
    return base + '/' + entry


def workbench(browser, origin, project, script):
    with candidate.InjectProxy(urlsplit(origin).netloc) as proxy:
        page = browser.new_page()
        frames = set()
        def connected(socket):
            for event, name in [('framereceived', 'ping'), ('framesent', 'pong')]:
                socket.on(event, lambda msg, name=name: frames.add(name) if f'"type":"{name}"' in str(msg) else None)
        page.on('websocket', connected)
        try:
            base = proxy.origin() + '/app/kimicode/web/'
            with page.expect_response(lambda r: r.url.endswith(script) and r.ok), \
                 page.expect_response(lambda r: '/api/v1/meta' in r.url and r.status == 200):
                page.goto(base + '?kimi_origin=invalid')
            assert page.url == base
            page.locator('.fnos-workspace summary').wait_for()
            page.locator('.fnos-workspace code').filter(has_text=str(project)).first.wait_for(state='attached')
            page.locator('[contenteditable=true]').first.wait_for(state='visible')
            overlay = page.locator('.ui-dialog__overlay')
            page.add_locator_handler(overlay, lambda: candidate.accept_test_project(page), no_wait_after=True)
            settle_deadline = time.monotonic() + 25
            quiet_until = time.monotonic() + 1.0
            while time.monotonic() < settle_deadline:
                if overlay.count() and overlay.is_visible():
                    candidate.accept_test_project(page)
                    quiet_until = time.monotonic() + 1.0
                    continue
                skip = page.get_by_role('button', name=re.compile('^(Skip|跳过)$'))
                if skip.count() and skip.first.is_visible():
                    skip.first.click()
                    quiet_until = time.monotonic() + 1.0
                    continue
                if time.monotonic() >= quiet_until:
                    break
                page.wait_for_timeout(100)
            page.wait_for_function('''() => {
                const a = [...document.querySelectorAll('.composer-attach')].find(el => el.getClientRects().length)
                return !!a && !a.closest('[inert]')
            }''', timeout=20000)
            assert page.locator('.toolbar-left .fnos-nas-button').count() == 0
            page.locator('.composer-attach:visible').first.click()
            nas_item = page.locator('.add-menu:visible .fnos-nas-button, .msheet-add:visible .fnos-nas-button').first
            nas_item.wait_for(state='visible')
            assert nas_item.evaluate("el => { const row = el.closest('.fnos-nas-entry'); return row && row.parentElement.children[1] === row; }")
            page.keyboard.press('Escape')
            page.locator('.add-menu, .msheet-add').wait_for(state='hidden')
            deadline = time.monotonic() + 22
            while len(frames) < 2 and time.monotonic() < deadline:
                page.wait_for_timeout(200)
            core(frames == {'ping', 'pong'}, 'heartbeat')
        finally:
            page.close()


def running_switch(root, request, control, npm, basic):
    source, target = control['id'], npm['id']
    switch = {'id': target, 'restart_from': source}
    # A stale dialog can never start a stopped service.
    request(SELECT, switch, expected=409)
    assert request('/api/status')['service'] == 'stopped'
    request('/api/service/startup', {'startup': 'manual'}, expected=204)
    with service(request, control) as api:
        request(SELECT, {'id': target}, expected=409)
        request(SELECT, {**switch, 'restart_from': target}, expected=409)
        request(SELECT, {**switch, 'id': '0.0.0-o1-node'}, expected=400)
        assert request(api + '/meta')['data']['server_version'] == control['version']

        # Simulate an incomplete target in the isolated version store.
        executable = root / 'private/engines' / target / 'kimi'
        missing = executable.with_name('kimi-unavailable')
        executable.rename(missing)
        try:
            reply = request(SELECT, switch, expected=503)
            assert '原服务已恢复运行' in reply['error']
        finally:
            missing.rename(executable)
        assert request('/api/engines')['current'] == source
        assert request('/api/status')['service'] == 'running'
        if basic:
            reply = request(SELECT, {**switch, 'id': basic['id']}, expected=409)
            assert reply['code'] == 'worktree_confirmation_required' and reply['affected_sessions'] == 1
            assert request('/api/engines')['current'] == source
            assert request('/api/status')['service'] == 'running'
        request(SELECT, switch, expected=204)
        state = request('/api/status')
        assert state['kimi_version'] == npm['version'] and state['service'] == 'running'
        assert state['startup'] == 'manual' and request('/api/engines')['current'] == target
        request(SELECT, {'id': source, 'restart_from': source}, expected=409)
        assert request('/api/engines')['current'] == target and request('/api/status')['service'] == 'running'
    select(root, request, source)
    assert request('/api/status')['service'] == 'stopped'
    print('Running switch, stale consent, failed probe recovery and manual startup preference passed', flush=True)


def exercise(root, origin, browser, args):
    request = client(origin)
    project = candidate.test_project(root)
    (project / 'compat.txt').write_text('preserve')
    # Seed with a known working engine so that a failed runner never counts as
    # a change to the target contract. Keep the release under test fixed.
    baseline = args.baseline
    if baseline == args.version:
        baseline = '2.10.0' if args.version == '2.10.1' else '2.9.1'
    try:
        control = install(request, baseline, args.download_source)
        assert control.get('adaptation') == 'fnos-worktree-v1'
        select(root, request, control['id'])
        request('/api/project', {'path': str(project)}, expected=204)
        with service(request, control) as api:
            original_script = check_package_web(root, request, control, api)
            old = ordinary(request, api, project)
            wt, directory = worktree(request, api, project)
            marker = directory / 'unsaved.txt'
            marker.write_text('keep me')
            if args.exercise_fallback:
                # Move the affected session past the first page before switching.
                body = session_body(request, api, project)
                for _ in range(50):
                    assert request(api + '/sessions', body)['code'] == 0
                page = request(api + '/sessions?archived=all&page_size=50')['data']
                assert page['has_more'] and wt not in {row['id'] for row in page['items']}
    except Incompatible as exc:
        raise RuntimeError('control engine failed') from exc
    print(f'Control {baseline} passed with an existing session and Worktree', flush=True)
    npm = install(request, args.version, args.download_source)
    engines = [npm]
    if args.exercise_fallback:
        basic = simulate_layout_change(root, request, args.version, args.download_source)
        check_format_change(root, npm, basic)
        engines.append(basic)
        running_switch(root, request, control, npm, basic)
    results = []
    # Test the adapted target last, since creating a second Worktree changes
    # the number of sessions that must be confirmed for basic targets.
    for item in sorted(engines, key=lambda e: 'adaptation' in e):
        print('Checking', item['id'], flush=True)
        adapted = item.get('adaptation') == 'fnos-worktree-v1'
        select(root, request, item['id'], impact=not adapted, ui=(origin, browser))
        with service(request, item) as api:
            ordinary(request, api, project, old)
            new = ordinary(request, api, project)
            search = candidate.search_available(request, api)
            try:
                if search:
                    result = request(api + '/search', {'query': 'compat'})
                    assert result['code'] == 0
                else:
                    request(api + '/search', {'query': 'compat'}, expected=404, raw=True)
                if adapted:
                    assert worktree(request, api, project, wt)[1] == directory
                    worktree(request, api, project)
                else:
                    worktree(request, api, project, denied=True)
                    request(api + '/sessions/' + wt, expected=403)
            except Incompatible as exc:
                raise RuntimeError('optional capability inconsistent with declaration') from exc
            assert marker.read_text() == 'keep me'
            script = check_package_web(root, request, item, api)
            request(original_script, expected=409, raw=True)
            workbench(browser, origin, project, script)
        select(root, request, control['id'])
        with service(request, control) as api:
            restored = check_package_web(root, request, control, api)
            assert Path(restored).name == Path(original_script).name
            request(script, expected=409, raw=True)
            for sid in (old, new):
                ordinary(request, api, project, sid)
            assert worktree(request, api, project, wt)[1] == directory and marker.read_text() == 'keep me'
        results.append({'id': item['id'], 'worktree': adapted, 'global_search': search,
                        'binary_sha256': item['binary_sha256']})
    return {'result': 'compatible' if npm.get('adaptation') else 'basic', 'engines': results,
            'control': baseline}


def probe(args):
    with tempfile.TemporaryDirectory(dir=OUT) as temp:
        root = Path(temp)
        target = root / 'target'
        target.mkdir()
        with tarfile.open(args.fpk) as outer:
            outer.extractall(root)
        with tarfile.open(root / 'app.tgz') as inner:
            inner.extractall(target)
        with candidate.server(root, target) as origin, candidate.sync_playwright() as tool:
            browser = tool.chromium.launch(executable_path=args.chromium, args=['--no-sandbox'])
            try:
                return exercise(root, origin, browser, args)
            finally:
                browser.close()


def verify(args):
    # One failure never triggers an issue. Repeat on fresh data and require
    # the same protocol failure after a passing control each time.
    try:
        return probe(args)
    except Incompatible as first:
        reason = str(first)
    try:
        probe(args)
    except Incompatible as second:
        if str(second) == reason:
            return {'result': 'incompatible', 'reason': reason}
    raise RuntimeError('inconsistent probe results')


def main():
    global candidate
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('fpk', type=Path)
    parser.add_argument('--version', required=True)
    parser.add_argument('--baseline', default='2.10.1')
    parser.add_argument('--chromium', default='/usr/bin/chromium', help='path to a Chromium-based browser')
    parser.add_argument('--download-source', choices=('npmjs', 'npmmirror'), default='npmjs')
    parser.add_argument('--output', type=Path)
    parser.add_argument('--node-only', action='store_true', help=argparse.SUPPRESS)
    parser.add_argument('--exercise-fallback', action='store_true', help='simulate a missing optional anchor in an unpacked test copy')
    args = parser.parse_args()
    if not all(VERSION.fullmatch(v) for v in (args.version, args.baseline)):
        parser.error('expected stable Kimi versions')
    if not __debug__:
        parser.error('do not disable test assertions')
    spec = importlib.util.spec_from_file_location('candidate', BASE / 'scripts/test-engine-candidate.py')
    candidate = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(candidate)
    OUT.mkdir(exist_ok=True)
    subprocess.run(['bash', BASE / 'scripts/audit.sh', args.fpk], check=True)
    report = {'version': args.version, 'runtimes': ['node'], **verify(args)}
    rendered = json.dumps(report, indent=2) + '\n'
    print(rendered, end='')
    if args.output:
        args.output.write_text(rendered)
    if report['result'] == 'incompatible':
        raise SystemExit(2)


if __name__ == '__main__':
    main()
