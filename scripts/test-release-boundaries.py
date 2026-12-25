"""Check the actual FPK with simulated identity; only error/cancel cases replace the installer."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import http.client
import importlib.util
import json
from pathlib import Path
import re
import secrets
import subprocess
import tarfile
import tempfile
import time
from unittest.mock import patch
from urllib.parse import urlsplit

BASE = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location('candidate', BASE / 'scripts/test-engine-candidate.py')
candidate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(candidate)

HELPER = '''import json, pathlib, subprocess, sys
root = pathlib.Path(sys.argv[2]).parent
child = subprocess.Popen([sys.executable, '-I', '-B', '-c',
    'import signal,time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(30)'])
(root / 'helper-ready').write_text(str(child.pid))
child.wait()
print(json.dumps({'id':sys.argv[3]}))
'''


def live(pid):
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(') ', 1)[1][0] not in 'ZX'
    except FileNotFoundError:
        return False


def native_web(origin, request, project, password):
    settings = json.loads(request('/api/web-access'))
    lan = f"http://127.0.0.1:{settings['listening_port']}"
    with candidate.sync_playwright() as tool:
        browser = candidate.launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
        try:
            admin = browser.new_page(viewport={'width':320,'height':780}, extra_http_headers=candidate.HEADERS)
            admin.goto(origin + '/app/kimicode/#overview')
            link = admin.get_by_role('link', name=re.compile('^打开原生 Web'))
            link.wait_for(timeout=10000)
            assert link.get_attribute('href') == lan + '/app/kimicode/web/'
            assert not admin.get_by_role('link', name='进入工作台').count()
            assert admin.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
            page = browser.new_page(viewport={'width':390,'height':844})
            errors, sockets = [], []
            page.on('response', lambda res: errors.append(res.status) if res.status >= 400 else None)
            page.on('websocket', lambda ws: sockets.append(urlsplit(ws.url).path))
            page.goto(lan + '/')
            page.locator('#password').fill(password)
            with page.expect_response(lambda r: r.url.endswith('/api/v1/meta'), timeout=15000) as result:
                page.get_by_role('button', name='登录工作台').click()
            assert result.value.json()['data']['server_version'] == '2.10.0'
            page.locator('body').get_by_text(project.name, exact=True).first.wait_for(timeout=15000)
            assert not page.locator('meta[name=fnos-instance], script[src*="plugins/fnos"]').count()
            api = result.value.url.removesuffix('/meta')
            assert re.fullmatch(re.escape(lan) + r'/app/kimicode/web/instance/[a-f0-9-]+/api/v1', api)
            assert urlsplit(api).path + '/ws' in sockets and not errors, errors
            assert page.request.get(lan + '/app/kimicode/api/status').status == 404
            assert page.request.get(lan + '/api/v1/meta').status == 404
            assert page.request.get(lan + '/app/kimicode/web/api/v1/meta').status == 409
            headers = {'Origin':lan}
            workspaces = page.request.get(api + '/workspaces').json()['data']['items']
            ws = next(item for item in workspaces if item['root'] == str(project))
            created = page.request.post(api + '/sessions', headers=headers, data={'workspace_id':ws['id'], 'metadata':{'cwd':str(project)}})
            session = created.json()['data']
            assert session['environment_id'] == 'fnos' and session['environment_cwd'] == str(project)
            detail = api + '/sessions/' + session['id']
            assert page.request.post(detail + '/profile', headers=headers, data={}).json()['data']['agent']['permission_mode'] == 'manual'
            assert page.request.post(api + '/sessions', headers=headers, data={'workspace_id':ws['id'], 'worktree':{}}).status == 403
            with page.expect_response(lambda r: r.url.endswith('/api/v1/meta'), timeout=15000):
                page.goto(lan + '/sessions/' + session['id'])
            assert urlsplit(page.url).path == '/sessions/' + session['id']
            assert page.request.post(lan + '/app/kimicode/web/_logout', headers=headers).status == 204
            assert page.request.get(api + '/meta').status == 401
        finally:
            browser.close()


def check(root, target, scenario):
    original = subprocess.Popen
    helper = root / 'audit-helper.py'
    helper.write_text(HELPER)
    tools = root / 'switch-test-tools'
    if scenario == 'switch':
        tools.mkdir()

    def launch(*args, **kwargs):
        env = kwargs.get('env')
        if env and 'KIMICODE_ENGINE_HELPER' in env:
            if scenario in ('cancel', 'errors'):
                kwargs['env'] = {**env, 'KIMICODE_ENGINE_HELPER': str(helper)}
            elif scenario == 'switch':
                kwargs['env'] = {**env, 'PATH': f"{tools}:{env['PATH']}"}
        return original(*args, **kwargs)

    # Production supervisor remains unchanged. Replace only the external
    # installer to make process lifetime and cancellation deterministic.
    with patch.object(candidate.subprocess, 'Popen', launch), candidate.server(root, target) as origin:
        def request(path, body=None, expected=200):
            connection = http.client.HTTPConnection(urlsplit(origin).netloc, timeout=100)
            try:
                headers = {**candidate.HEADERS, 'Origin': origin}
                data = None if body is None else json.dumps(body).encode()
                if data is not None:
                    headers['Content-Type'] = 'application/json'
                connection.request('GET' if data is None else 'POST', '/app/kimicode' + path, data, headers)
                response = connection.getresponse()
                result = response.read()
                assert response.status == expected, (path, response.status, expected)
                return result
            finally:
                connection.close()

        def start_engine(version):
            request('/api/service/start', {}, 202)
            deadline = time.monotonic() + 20
            while True:
                state = json.loads(request('/api/status'))
                if state['service'] == 'running': break
                assert state['service'] != 'error' and time.monotonic() < deadline, state.get('error')
                time.sleep(.1)
            assert state['kimi_version'] == version
            assert not state['native_web']
            instance = re.search(r'name="fnos-instance" content="([a-f0-9-]+)"', request('/web/').decode())[1]
            api = f'/web/instance/{instance}/api/v1'
            assert json.loads(request(api + '/meta'))['data']['server_version'] == version
            candidate.check_config_warnings(json.loads(request(api + '/config')))
            return api

        def check_startup_ui(installed):
            shots = candidate.SCREENSHOTS
            shots.mkdir(parents=True, exist_ok=True)
            with candidate.sync_playwright() as playwright:
                browser = candidate.launch_browser(playwright,args=['--no-sandbox', '--lang=zh-CN'])
                try:
                    page = browser.new_page(viewport={'width': 320, 'height': 780}, extra_http_headers=candidate.HEADERS)
                    page.goto(origin + '/app/kimicode/#providers')
                    modes = page.get_by_role('group', name='Kimi 服务启动方式')
                    follow = modes.get_by_role('button', name='跟随应用启动')
                    manual = modes.get_by_role('button', name='手动启动')
                    follow.wait_for()
                    assert follow.is_disabled() == manual.is_disabled() == (not installed)
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
                    assert follow.get_attribute('aria-pressed') == 'true'
                    page.screenshot(path=str(shots / ('startup-active.png' if installed else 'startup-empty.png')))
                    if installed:
                        for button, mode in [(manual, 'manual'), (follow, 'follow')]:
                            with page.expect_response(lambda r: r.url.endswith('/api/service/startup')) as response:
                                button.click()
                            assert response.value.status == 204
                            page.reload()
                            assert button.get_attribute('aria-pressed') == 'true'
                            assert json.loads(request('/api/status'))['startup'] == mode
                    else:
                        assert '请先在「服务版本」' in page.locator('#startup-help').inner_text()
                        request('/api/service/startup', {'startup': 'manual'}, 409)
                finally:
                    browser.close()

        if scenario == 'environment':
            check_startup_ui(False)
            shots = candidate.SCREENSHOTS
            shots.mkdir(parents=True, exist_ok=True)
            result = json.loads(request('/api/engines/environment'))
            assert result['node_installer']['available'], result['node_installer']
            assert result['sandbox_status'] == 'verified', result['sandbox_status']
            for key in ['node', 'npm', 'python', 'git', 'shell']:
                tool = next(tool for tool in result['sandbox'] if tool['id'] == key)
                assert tool['available'], key
            with candidate.sync_playwright() as playwright:
                browser = candidate.launch_browser(playwright,args=['--no-sandbox', '--lang=zh-CN'], headless=True)
                try:
                    for scheme in ['light', 'dark']:
                        context = browser.new_context(viewport={'width':390,'height':844}, color_scheme=scheme, extra_http_headers=candidate.HEADERS)
                        page = context.new_page()
                        page.goto(origin + '/app/kimicode/#configuration')
                        page.locator('.runtime-environment summary').click()
                        page.get_by_text('服务安装使用：', exact=False).wait_for(timeout=30000)
                        assert page.locator('.runtime-tools dt').all_text_contents() == [tool['name'] for tool in result['host']]
                        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
                        page.screenshot(path=str(shots / f'runtime-environment-{scheme}.png'), full_page=True)
                        context.close()
                finally:
                    browser.close()
            print('PASS actual FPK: host/sandbox environment probes and mobile light/dark UI')
            return

        if scenario == 'switch':
            old, new = '2.9.1-o1-node', '2.10.0-o1-node'
            for engine in (old, new):
                result = json.loads(request('/api/engines/download', {'id': engine, 'download_source': 'npmmirror'}))
                assert result['id'] == engine and result['adaptation'] == 'fnos-worktree-v1'
            check_startup_ui(False)
            request('/api/engines/select', {'id': old}, 204)
            check_startup_ui(True)
            assert json.loads(request('/api/status'))['service'] == 'stopped'
            print('PASS startup mode disabled before selection, persisted manual/follow after selection at 320px')
            project = root / 'switch-project'
            project.mkdir()
            request('/api/project', {'path': str(project)}, 204)
            markers = [project / 'sentinel', root / 'private/kimi/sentinel']
            for marker in markers:
                marker.write_text('preserved')
            # Simulate free space on the copy destination without filling the NAS.
            # A failed probe must never even start cp or modify the saved selection.
            df, cp = tools / 'df', tools / 'cp'
            df.write_text('#!/bin/sh\n[ "$4" = "$HOME/private" ] || exit 1\nprintf "Avail\\n  1\\n"\n')
            cp.write_text('#!/bin/sh\ntouch "$HOME/copy-started"\nexit 1\n')
            df.chmod(0o700)
            cp.chmod(0o700)
            try:
                failure = json.loads(request('/api/engines/select', {'id': new}, 503))
                assert '预检空间不足' in failure['error'], failure
                assert not (root / 'copy-started').exists()
                assert not list((root / 'private').glob('.home-copy-*'))
                assert json.loads(request('/api/engines'))['current'] == old
                assert all(marker.read_text() == 'preserved' for marker in markers)
            finally:
                df.unlink()
                cp.unlink()
            print('PASS actual FPK: low destination space stops selection before cp and preserves the old engine')
            binary = root / 'private/engines' / new / 'kimi'
            saved = binary.rename(binary.with_name('kimi.missing'))
            try:
                request('/api/engines/select', {'id': new}, 503)
                assert json.loads(request('/api/status'))['kimi_version'] == '2.9.1'
                assert not list((root / 'private').glob('.home-copy-*'))
            finally:
                saved.rename(binary)
            for engine in (new, old):
                request('/api/engines/select', {'id': engine}, 204)
                assert json.loads(request('/api/status'))['kimi_version'] == engine.split('-')[0]
                assert all(marker.read_text() == 'preserved' for marker in markers)
                if engine == new:
                    start_engine('2.10.0')
                    request('/api/service/stop', {}, 204)
                    # A real config warning must still get through; never hide it in the proxy.
                    config = root / 'private/kimi/config.toml'
                    original_config = config.read_bytes()
                    try:
                        config.write_bytes(original_config + b'\n[database]\nglobal_search = true\n')
                        api = start_engine('2.10.0')
                        warnings = json.loads(request(api + '/config'))['data']['warnings']
                        assert any(w.get('domain') == 'database' and "'global_search'" in w['message'] for w in warnings)
                        request('/api/service/stop', {}, 204)
                    finally:
                        config.write_bytes(original_config)
            api = start_engine('2.9.1')
            workspaces = json.loads(request(api + '/workspaces'))['data']['items']
            workspace = next(item for item in workspaces if item['root'] == str(project))
            created = json.loads(request(api + '/sessions', {'workspace_id': workspace['id'], 'metadata': {'cwd': str(project)}}))
            original = created['data']['id']
            fork = json.loads(request(api + f'/sessions/{original}:fork', {'title': 'switchcandidate'}))
            expected_id = fork['data']['id']
            deadline = time.monotonic() + 10
            while True:
                search = json.loads(request(api + '/search', {'query': 'switchcandidate'}))
                assert search['code'] == 0, search
                hits = {item['session_id'] for item in search['data']['items']}
                if hits or time.monotonic() >= deadline: break
                time.sleep(.2)
            assert hits == {expected_id}, search
            request(api + '/search', {'query': 'candidate', 'container': {'session_id': 'missing'}}, 403)
            request('/api/service/stop', {}, 204)
            print('PASS actual FPK: failed precheck preserves 2.9.1; switch to 2.10.0 and back with home and project intact; 2.9.1 search and scope checks')
            return

        if scenario in ('legacy', 'native'):
            if scenario == 'legacy':
                catalog = json.loads(request('/api/engines/catalog?runtime=node'))
                assert all(tuple(map(int, item['version'].split('.'))) >= (2,8,0) for item in catalog['items'])
                versions, runtime, source = ['2.8.1', '2.8.0'], 'node', 'npmmirror'
            else:
                versions, runtime, source = ['2.10.0'], 'native', 'official'
            project = root / 'test-project'; project.mkdir()
            (project / 'sentinel').write_text('preserved')
            for version in versions:
                engine_id = f'{version}-o1-{runtime}'
                result = json.loads(request('/api/engines/download', {'id': engine_id, 'download_source': source}))
                assert result['version'] == version and result['runtime'] == runtime and 'adaptation' not in result
                if scenario == 'native':
                    lock = dict(line.split('=', 1) for line in (BASE / 'scripts/kimi-2.10.0.lock').read_text().splitlines() if line.startswith('KIMI_'))
                    assert result['binary_sha256'] == lock['KIMI_BINARY_SHA256']
                request('/api/engines/select', {'id': engine_id}, 204)
                request('/api/project', {'path':str(project)}, 204)
                if scenario == 'native':
                    assert not (root / 'private/engines' / engine_id / 'web').exists()
                    state = json.loads(request('/api/status'))
                    assert state['native_web'] and not state['workspace_available'] and '内网访问' in state['workspace_message']
                    request('/api/service/start', {}, 409)
                    assert not json.loads(request('/api/web-access'))['enabled']
                    npm = '2.10.1-o1-node'
                    request('/api/engines/download', {'id':npm, 'download_source':'npmmirror'})
                    request('/api/engines/select', {'id':npm}, 204)
                    api = start_engine('2.10.1')
                    failure = json.loads(request('/api/engines/select', {'id':engine_id,'restart_from':npm}, 409))
                    assert '内网访问' in failure['error']
                    assert json.loads(request(api + '/meta'))['data']['server_version'] == '2.10.1'
                    assert not json.loads(request('/api/status'))['native_web']
                    assert not json.loads(request('/api/web-access'))['enabled']
                    request('/api/service/stop', {}, 204)
                    password = secrets.token_hex(16)
                    request('/api/web-access', {'enabled':True,'port':5494,'auth_enabled':True,'password':password}, 204)
                    api = start_engine('2.10.1')
                    request('/api/engines/select', {'id':engine_id,'restart_from':npm}, 204)
                    state = json.loads(request('/api/status'))
                    assert state['service'] == 'running' and state['native_web'] and state['workspace_available']
                    request('/web/', expected=403)
                    request(api + '/meta', expected=403)
                    native_web(origin, request, project, password)
                else:
                    start_engine(version)
                request('/api/service/stop', {}, 204)
                assert (project / 'sentinel').read_text() == 'preserved'
            if scenario == 'native':
                print('PASS actual FPK: 2.10.0 native verified against lock, selected, started and stopped without Worktree')
                # The 2.10.1 binary downloads successfully but cannot bind new sessions to fnos.
                native = '2.10.1-o1-native'
                lock = dict(line.split('=', 1) for line in (BASE / 'scripts/kimi-2.10.1.lock').read_text().splitlines() if line.startswith('KIMI_'))
                result = json.loads(request('/api/engines/download', {'id': native, 'download_source': 'official'}))
                assert result['id'] == native and result['binary_sha256'] == lock['KIMI_BINARY_SHA256']
                assert 'adaptation' not in result
                failure = json.loads(request('/api/engines/select', {'id': native}, 503))
                assert '项目隔离' in failure['error'] and 'npm' in failure['error'], failure
                assert json.loads(request('/api/engines'))['current'] == '2.10.0-o1-native'
                assert (project / 'sentinel').read_text() == 'preserved'
                assert not list((root / 'private').glob('.home-copy-*'))
                print('PASS actual FPK: native 2.10.1 verified, blocked at session precheck, 2.10.0 preserved')
                return
            failure = request('/api/engines/download', {'id':'2.7.3-o1-node','download_source':'npmmirror'}, 503)
            assert b'npm_dependencies_required' in failure
            print('PASS actual FPK: verified 2.8.1/2.8.0 installs without Worktree; 2.7.x npm rejected explicitly')
            return

        if scenario == 'errors':
            for code in ['node_missing','node_version','node_permission','adaptation_unsupported','integrity_mismatch','disk_full','permission_denied','installed_conflict']:
                helper.write_text('import json,sys\nprint(json.dumps({"error":{"code":'+repr(code)+',"message":"secret-audit-sentinel"}}))\nsys.exit(1)\n')
                result = request('/api/engines/download', {'id':'2.8.1-o1-node'}, 503)
                assert code.encode() in result, code
                assert b'secret-audit-sentinel' not in result
            for stage, label in [('adaptation', '工作区适配'), ('secret-audit-stage', '安装器')]:
                payload = {'error': {'code': 'adaptation_unsupported', 'stage': stage, 'message': 'secret-audit-sentinel'}}
                helper.write_text(f'import sys\nprint({json.dumps(payload)!r})\nsys.exit(1)\n')
                result = json.loads(request('/api/engines/download', {'id':'2.10.0-o1-node','download_source':'npmmirror'}, 503))
                reason = result['error']
                assert all(part in reason for part in ['2.10.0-o1-node', 'npmmirror', label, '[adaptation_unsupported]']), reason
                logs = request('/api/logs').decode()
                assert reason in logs and 'secret-audit-' not in logs and 'secret-audit-' not in reason
            helper.write_text('import json,sys\n' +
                              'if sys.argv[1] == "catalog":\n' +
                              '    print(json.dumps([{"id":"2.10.0-o1-node","version":"2.10.0","runtime":"node","device_login":False,"source":"official"}]))\n' +
                              'else:\n' +
                              '    print(json.dumps({"error":{"code":"network_error","stage":"metadata"}}))\n' +
                              '    sys.exit(1)\n')
            with candidate.sync_playwright() as playwright:
                browser = candidate.launch_browser(playwright,args=['--no-sandbox', '--lang=zh-CN'], headless=True)
                try:
                    page = browser.new_page(viewport={'width':390, 'height':844}, extra_http_headers=candidate.HEADERS)
                    page.goto(origin + '/app/kimicode/#configuration')
                    page.get_by_label('下载源', exact=True).select_option('npmmirror')
                    page.get_by_role('button', name='检查官方更新').last.click()
                    page.get_by_role('button', name='下载 2.10.0-o1-node', exact=True).click()
                    alert = page.get_by_role('alert').filter(has_text='[metadata_network]')
                    alert.wait_for(timeout=5000)
                    assert '2.10.0-o1-node · npmmirror · npm 元数据' in alert.inner_text()
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
                finally:
                    browser.close()
            request('/api/engines/download', {'id':'2.11.0-o2-node','download_source':'official'}, 400)
            request('/api/engines/download', {'id':'2.11.0-o2-node-basic'}, 400)
            result = json.loads(request('/api/engines/download', {'id':'2.11.0-o2-node'}, 503))
            reason = result['error']
            assert all(part in reason for part in ['2.11.0-o2-node', 'npmjs', 'npm 元数据', '[metadata_network]']), reason
            helper.write_text('import json,sys\n' +
                              'if sys.argv[1] == "catalog":\n' +
                              '    print(json.dumps([{"id":"2.11.0-o2-node","version":"2.11.0","runtime":"node","device_login":False,"source":"official"}]))\n' +
                              'else:\n' +
                              '    print(json.dumps({"error":{"code":"network_error","stage":"metadata"}}))\n' +
                              '    sys.exit(1)\n')
            with candidate.sync_playwright() as playwright:
                browser = candidate.launch_browser(playwright,args=['--no-sandbox', '--lang=zh-CN'], headless=True)
                try:
                    page = browser.new_page(viewport={'width':390, 'height':844}, extra_http_headers=candidate.HEADERS)
                    page.goto(origin + '/app/kimicode/#configuration')
                    page.get_by_role('button', name='检查官方更新').last.click()
                    page.get_by_role('button', name='下载 2.11.0-o2-node', exact=True).click()
                    alert = page.get_by_role('alert').filter(has_text='[metadata_network]')
                    alert.wait_for(timeout=5000)
                    assert '2.11.0-o2-node · npmjs · npm 元数据' in alert.inner_text()
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
                finally:
                    browser.close()
            print('PASS actual FPK: download version, source, safe stage and reason in API, mobile UI and logs')
            return

        if scenario == 'logs':
            log = root / 'private/kimi/logs/kimi-code.log'
            log.parent.mkdir(parents=True, exist_ok=True)
            log.write_text('\n'.join([
                '{"api_key":"audit-json-sentinel"}',
                'Cookie: session=audit-cookie-sentinel; other=audit-cookie-other',
                'password= audit-password-sentinel',
                'api_key=audit-first-sentinel api_key=audit-second-sentinel',
                '密钥提示 K TOKEN : "audit-unicode-sentinel"',
                'plain diagnostic line',
            ]))
            result = request('/api/logs/engine')
            assert b'audit-' not in result, 'synthetic credential leaked'
            assert b'plain diagnostic line' in result
            suffix = b'\ncomplete diagnostic line\n'
            limit = 8 * 1024 * 1024
            log.write_bytes(b'a' + '中'.encode() + b'a' * (limit - 2 - len(suffix)) + suffix)
            result = request('/api/logs/engine')
            assert result == suffix[1:], 'partial UTF-8/credential line must be discarded'
            assert len(result) <= limit
            print('PASS actual FPK: structured/repeated log redaction and UTF-8 tail')
            return

        engine_root = root / 'private/engines'
        engine_root.mkdir(parents=True, exist_ok=True)
        temp = engine_root / 'tmpboundary'
        temp.mkdir()
        keep = engine_root / '2.8.1-o1-node'
        keep.mkdir()
        child = None
        try:
            with ThreadPoolExecutor(max_workers=1) as pool:
                download = pool.submit(request, '/api/engines/download', {'id':'2.9.1-o1-node'}, 503)
                deadline = time.monotonic() + 5
                ready = root / 'private/helper-ready'
                while not ready.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                assert ready.exists(), 'controlled installer did not start'
                child = int(ready.read_text())
                assert live(child)
                request('/api/engines/cancel', {'id':'2.8.0-o1-node'}, 409)
                assert live(child) and temp.exists(), 'mismatched cancel changed active task'
                request('/api/engines/cancel', {'id':'2.9.1-o1-node'}, 204)
                assert not live(child), 'cancel returned before child exited'
                download.result(timeout=10)
                assert not temp.exists() and keep.exists(), 'cleanup damaged installed version or left temporary data'
                request('/api/engines/cancel', {'id':'2.9.1-o1-node'}, 409)
            print('PASS actual FPK: matching cancel waits for stubborn child exit, then cleans only temporaries')
        finally:
            if child is not None and live(child):
                import os
                import signal
                os.kill(child, signal.SIGKILL)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('fpk', type=Path)
    parser.add_argument('--scenario', choices=['all', 'logs', 'cancel', 'errors', 'environment', 'legacy', 'native', 'switch'], default='all')
    args = parser.parse_args()
    subprocess.run(['bash', str(BASE / 'scripts/audit.sh'), str(args.fpk.resolve())], cwd=BASE, check=True)
    for scenario in (['logs', 'cancel', 'errors', 'environment', 'legacy', 'native', 'switch'] if args.scenario == 'all' else [args.scenario]):
        with tempfile.TemporaryDirectory(prefix='release-boundaries-', dir=BASE / 'scripts/out') as folder:
            root = Path(folder)
            target = root / 'target'
            target.mkdir()
            with tarfile.open(args.fpk) as outer:
                outer.extractall(root)
            with tarfile.open(root / 'app.tgz') as inner:
                inner.extractall(target)
            check(root, target, scenario)
            if scenario == 'native':
                # A legacy install may still have the old copied Web directory.
                old_web = root / 'private/engines/2.10.0-o1-native/web'
                old_web.mkdir()
                (old_web / 'index.html').write_text('unused')
                with candidate.server(root, target) as origin:
                    with candidate.sync_playwright() as tool:
                        client = tool.request.new_context(extra_http_headers=candidate.HEADERS)
                        deadline = time.monotonic() + 20
                        while True:
                            state = client.get(origin + '/app/kimicode/api/status').json()
                            if state['service'] == 'running':
                                break
                            assert state['service'] == 'starting' and time.monotonic() < deadline, state['service']
                            time.sleep(.1)
                        assert state['native_web'] and state['workspace_available']
                        assert client.get(origin + '/app/kimicode/web/').status == 403
                        assert (old_web / 'index.html').read_text() == 'unused'
                        client.dispose()
                print('PASS actual FPK: native follows startup with saved proxy settings')


if __name__ == '__main__':
    main()
