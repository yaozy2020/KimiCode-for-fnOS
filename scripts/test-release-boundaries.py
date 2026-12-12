"""Check the actual FPK with simulated identity; only error/cancel cases replace the installer."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import http.client
import importlib.util
import json
from pathlib import Path
import re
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


def check(root, target, scenario):
    original = subprocess.Popen
    helper = root / 'audit-helper.py'
    helper.write_text(HELPER)

    def launch(*args, **kwargs):
        env = kwargs.get('env')
        if env and 'KIMICODE_ENGINE_HELPER' in env and scenario in ('cancel', 'errors'):
            kwargs['env'] = {**env, 'KIMICODE_ENGINE_HELPER': str(helper)}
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
            instance = re.search(r'name="fnos-instance" content="([a-f0-9-]+)"', request('/web/').decode())[1]
            api = f'/web/instance/{instance}/api/v1'
            assert json.loads(request(api + '/meta'))['data']['server_version'] == version
            candidate.check_config_warnings(json.loads(request(api + '/config')))
            return api

        if scenario == 'environment':
            shots = BASE / 'scripts/out/screenshots'
            shots.mkdir(parents=True, exist_ok=True)
            result = json.loads(request('/api/engines/environment'))
            assert result['node_installer']['available'], result['node_installer']
            assert result['sandbox_status'] == 'verified', result['sandbox_status']
            for key in ['node', 'npm', 'python', 'git', 'shell']:
                tool = next(tool for tool in result['sandbox'] if tool['id'] == key)
                assert tool['available'], key
            with candidate.sync_playwright() as playwright:
                browser = playwright.chromium.launch(executable_path='/usr/bin/chromium', args=['--no-sandbox'], headless=True)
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
            request('/api/engines/select', {'id': old}, 204)
            project = root / 'switch-project'
            project.mkdir()
            request('/api/project', {'path': str(project)}, 204)
            markers = [project / 'sentinel', root / 'private/kimi/sentinel']
            for marker in markers:
                marker.write_text('preserved')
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
                start_engine(version)
                request('/api/service/stop', {}, 204)
                assert (project / 'sentinel').read_text() == 'preserved'
            if scenario == 'native':
                print('PASS actual FPK: 2.10.0 native verified against lock, selected, started and stopped without Worktree')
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
                browser = playwright.chromium.launch(executable_path='/usr/bin/chromium', args=['--no-sandbox'], headless=True)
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


if __name__ == '__main__':
    main()
