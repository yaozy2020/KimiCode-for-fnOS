#!/usr/bin/env python3
"""Run management UI regressions against web/dist with isolated API fixtures.

Requires Python Playwright and Chromium. Does not contact a NAS or model provider.
Build the management UI before running this script.
"""
import argparse
import functools
import json
import threading
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parent.parent
BASE = '/app/kimicode/'
PROJECT = '/vol1/1000/projects/' + 'long-project-name-' * 12
STATUS = {
    'owner': None, 'current_user': {'uid': 1000, 'username': '管理员'},
    'authenticated': False, 'service': 'stopped',
    'project': None, 'projects': [{'path': PROJECT, 'authorized': True, 'writable': True}],
    'kimi_version': '2.10.0', 'engine_installed': True, 'error': None,
    'workspace_available': True, 'workspace_message': None, 'setup_completed': True,
}
EVENT_SOURCE = """
window.logStreams = [];
window.EventSource = class extends EventTarget {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSED = 2;
  constructor(url) {
    super(); this.url = url; this.closed = false; this.readyState = 0; window.logStreams.push(this);
  }
  close() { this.closed = true; this.readyState = 2; }
  emit(type, data = '') {
    if (type === 'open') this.readyState = 1;
    if (type === 'error' && !this.closed) this.readyState = 0;
    this['on' + type]?.({ data });
  }
};
"""


class Handler(SimpleHTTPRequestHandler):
    def do_GET(self):
        if not urlsplit(self.path).path.startswith(BASE):
            self.send_error(404)
            return
        self.path = self.path[len(BASE) - 1:]
        super().do_GET()

    def log_message(self, *_args):
        pass


def release(index):
    return {'id': f'2.9.{index}', 'version': f'2.9.{index}', 'runtime': 'node',
            'adaptation': 'fnos-worktree-v1', 'source': 'official'}


def fixtures(page, local_count=11, catalog_count=3):
    local = [release(index) for index in range(local_count)]
    remote = [{**release(100 + index), 'installed': False} for index in range(catalog_count)]
    state = {'logs': '2026-12-16 12:00:00 管理服务已启动\n', 'hold_logs': False,
             'pending_logs': [], 'catalog_error': False, 'status': {**STATUS}, 'local': local, 'remote': remote}

    def api(route):
        path = urlsplit(route.request.url).path.removeprefix(BASE + 'api')
        query = parse_qs(urlsplit(route.request.url).query)
        offset = int(query.get('offset', ['0'])[0])
        if path == '/status':
            data = state['status']
        elif path == '/csrf':
            data = {'token': 'ui-fixture', 'expires_in': 300}
        elif path == '/web-access':
            data = {'enabled': False, 'port': 5494, 'listening_port': None,
                    'auth_enabled': False, 'password_configured': False, 'error': None}
        elif path == '/engines':
            data = {'items': local[offset:offset + 10], 'total': len(local), 'current': local[0]['id'] if local else '', 'bundled': ''}
        elif path == '/engines/catalog':
            if state['catalog_error']:
                route.fulfill(status=502, content_type='application/json', body='{"error":"catalog unavailable"}')
                return
            data = {'items': remote, 'total': len(remote), 'offset': 0, 'limit': 10}
        elif path == '/engines/environment':
            data = {'host': [], 'sandbox': [], 'sandbox_status': 'verified',
                    'node_installer': {'available': True, 'path': '/usr/bin/node', 'version': '24.22.3', 'reason': None}}
        elif path == '/auth/device':
            data = {'status': 'idle'}
        elif path == '/logs':
            if state['hold_logs']:
                state['pending_logs'].append(route)
                return
            route.fulfill(status=200, content_type='text/plain', body=state['logs'])
            return
        elif path in ('/providers', '/models'):
            data = {'code': 0, 'data': {'items': []}}
        else:
            raise AssertionError(f'Unexpected management API request {path}')
        route.fulfill(status=200, content_type='application/json', body=json.dumps(data))

    page.route('**/api/**', api)
    page.add_init_script(EVENT_SOURCE)
    return state


def navigation(page, origin):
    fixtures(page)
    page.goto(origin + BASE + '#overview')
    page.get_by_role('heading', name='服务概览', exact=True).wait_for()
    for section in ('configuration', 'authorization', 'logs'):
        page.locator(f'.section-nav [data-section="{section}"]').click()
        expect(page).to_have_url(origin + BASE + '#' + section)
        if section == 'authorization':
            page.locator('#project-path').fill('/vol1/1000/unsaved-project')
    history_length = page.evaluate('history.length')
    page.locator('.section-nav [data-section="logs"]').click()
    assert page.evaluate('history.length') == history_length, 'Active section must not add duplicate history'
    page.go_back()
    expect(page).to_have_url(origin + BASE + '#authorization')
    expect(page.get_by_role('heading', name='项目授权', exact=True)).to_be_visible()
    expect(page.locator('#project-path')).to_have_value('/vol1/1000/unsaved-project')
    page.go_forward()
    expect(page.get_by_role('heading', name='管理日志', exact=True)).to_be_visible()
    page.reload()
    expect(page.get_by_role('heading', name='管理日志', exact=True)).to_be_visible()


def device_navigation(page, origin):
    state = fixtures(page)
    page.goto(origin + BASE + '#overview')
    page.get_by_role('button', name='账号登录（可选）', exact=True).click()
    expect(page).to_have_url(origin + BASE + '#device')
    page.reload()
    expect(page.get_by_role('heading', name='登录 Kimi', exact=True)).to_be_visible()
    expect(page.locator('.section-nav [data-section="overview"]')).to_have_attribute('aria-current', 'page')
    state['status']['authenticated'] = True
    page.get_by_role('button', name='检查登录状态', exact=True).click()
    expect(page).to_have_url(origin + BASE + '#overview')
    expect(page.get_by_role('heading', name='服务概览', exact=True)).to_be_visible()


def pagination(page, origin):
    fixtures(page)
    page.goto(origin + BASE + '#configuration')
    expect(page.locator('.engine-row')).to_have_count(10)
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.get_by_text('第 1 / 2 页 · 共 14 个版本', exact=True)).to_be_visible()
    page.get_by_role('button', name='下一页', exact=True).click()
    expect(page.locator('.engine-row')).to_have_count(4)
    expect(page.locator('.engine-version')).to_have_text(['2.9.3', '2.9.2', '2.9.1', '2.9.0'])
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.locator('.engine-version')).to_have_text([f'2.9.{n}' for n in (102, 101, 100, 10, 9, 8, 7, 6, 5, 4)])


def pagination_boundaries(page, origin):
    fixtures(page, local_count=19, catalog_count=3)
    page.goto(origin + BASE + '#configuration')
    expect(page.locator('.engine-row')).to_have_count(10)
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.get_by_text('第 1 / 3 页 · 共 22 个版本', exact=True)).to_be_visible()
    page.get_by_role('button', name='下一页', exact=True).click()
    expect(page.locator('.engine-row')).to_have_count(10)
    expect(page.locator('.engine-version').last).to_have_text('2.9.2')
    page.get_by_role('button', name='下一页', exact=True).click()
    expect(page.locator('.engine-version')).to_have_text(['2.9.1', '2.9.0'])
    page.locator('#engine-runtime').select_option('native')
    expect(page.get_by_text('第 2 / 2 页 · 共 19 个版本', exact=True)).to_be_visible()
    expect(page.locator('.engine-row')).to_have_count(9)


def catalog_failure(page, origin):
    state = fixtures(page)
    state['catalog_error'] = True
    page.goto(origin + BASE + '#overview')
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.get_by_text('暂时无法获取官方版本目录，请检查网络后重试。', exact=True)).to_be_visible()
    expect(page.locator('.engine-row')).to_have_count(10)
    expect(page.get_by_text('第 1 / 2 页 · 共 11 个版本', exact=True)).to_be_visible()


def adaptation_failure(page, origin):
    fixtures(page, local_count=1)
    target = '2.10.1-o1-node'
    page.route('**/api/engines/catalog?*', lambda route: route.fulfill(json={'items': [
        {'id': target, 'version': '2.10.1', 'runtime': 'node', 'source': 'official'},
        {'id': '2.10.0-o1-node', 'version': '2.10.0', 'runtime': 'node', 'source': 'official'},
    ]}))
    message = f'{target} · npmmirror · 工作区适配：该版本的工作区适配结构不受支持，请选择其他版本 [adaptation_unsupported]'
    page.route('**/api/engines/download', lambda route: route.fulfill(status=503, json={'error': message}))
    page.set_viewport_size({'width': 320, 'height': 812})
    page.goto(origin + BASE + '#configuration')
    page.locator('#engine-download-source').select_option('npmmirror')
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    row = page.locator('.engine-row').filter(has_text=target)
    download = row.get_by_role('button', name='下载 ' + target, exact=True)
    download.press('Enter')
    expect(page.get_by_role('alert')).to_have_text(message)
    expect(row.get_by_role('alert')).to_be_visible()
    expect(download).to_have_accessible_description(message)
    expect(row.locator('.engine-tags')).to_have_count(0)
    expect(page.locator('.engine-version')).to_have_text([target, '2.10.0-o1-node', '2.9.0'])
    expect(page.locator('.engine-row').last).to_contain_text('使用中')
    expect(page.locator('#engine-download-source')).to_have_value('npmmirror')
    expect(page.get_by_role('button', name='下载 2.10.0-o1-node')).to_be_enabled()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.get_by_role('alert')).to_have_count(0)
    expect(download).to_have_accessible_description('')
    assert download.get_attribute('aria-describedby') is None


def rapid_logs_navigation(page, origin):
    state = fixtures(page)
    state['hold_logs'] = True
    with page.expect_request('**/api/logs'):
        page.goto(origin + BASE + '#logs')
    expect(page.get_by_text('正在读取管理日志…', exact=True)).to_be_visible()
    first = state['pending_logs'].pop()
    page.locator('.section-nav [data-section="overview"]').click()
    with page.expect_request('**/api/logs'):
        page.locator('.section-nav [data-section="logs"]').click()
    expect(page.get_by_text('正在读取管理日志…', exact=True)).to_be_visible()
    second = state['pending_logs'].pop()
    second.fulfill(status=200, content_type='text/plain', body='fresh log\n')
    expect(page.locator('.log-text')).to_have_text('fresh log')
    page.wait_for_function('window.logStreams.length === 1')
    first.fulfill(status=500, content_type='application/json', body='{"error":"stale error"}')
    page.wait_for_timeout(150)
    expect(page.locator('.log-text')).to_have_text('fresh log')
    expect(page.get_by_role('alert').filter(has_text='stale error')).to_have_count(0)
    assert page.evaluate('window.logStreams.length') == 1
    page.evaluate("window.logStreams[0].emit('message', '2026-12-16 12:01:00 fresh log')")
    expect(page.locator('.log-repeat')).to_have_text('（重复 2 次）')
    page.evaluate("window.logStreams[0].close(); window.logStreams[0].emit('error')")
    expect(page.get_by_text('实时连接已关闭，请刷新日志重试。', exact=True)).to_be_visible()
    state['hold_logs'] = False
    page.get_by_role('button', name='刷新日志', exact=True).click()
    page.wait_for_function('window.logStreams.length === 2')
    page.evaluate("window.logStreams[0].emit('message', 'must be ignored')")
    expect(page.get_by_text('must be ignored', exact=True)).to_have_count(0)


def logs_error_recovery(page, origin):
    state = fixtures(page)
    state['hold_logs'] = True
    with page.expect_request('**/api/logs'):
        page.goto(origin + BASE + '#logs')
    expect(page.get_by_text('正在读取管理日志…', exact=True)).to_be_visible()
    state['pending_logs'].pop().fulfill(status=503, content_type='application/json', body='{"error":"history unavailable"}')
    expect(page.get_by_role('alert').filter(has_text='history unavailable')).to_be_visible()
    assert page.evaluate('window.logStreams.length') == 0
    state['hold_logs'] = False
    page.get_by_role('button', name='刷新日志', exact=True).click()
    expect(page.locator('.log-line')).to_have_count(1)
    page.wait_for_function('window.logStreams.length === 1')
    expect(page.get_by_role('alert').filter(has_text='history unavailable')).to_have_count(0)


def stale_logs(page, origin):
    state = fixtures(page)
    state['hold_logs'] = True
    page.goto(origin + BASE + '#logs')
    page.wait_for_function("document.querySelector('h1')?.textContent === '管理日志'")
    expect(page.get_by_text('正在读取管理日志…', exact=True)).to_be_visible()
    page.wait_for_timeout(150)
    assert state['pending_logs'], 'Log history request should be pending'
    page.locator('.section-nav [data-section="overview"]').click()
    state['pending_logs'].pop().fulfill(status=200, content_type='text/plain', body='delayed log\n')
    page.wait_for_timeout(150)
    assert page.evaluate('window.logStreams.length') == 0, 'Leaving logs must prevent a late EventSource connection'
    state['hold_logs'] = False
    page.locator('.section-nav [data-section="logs"]').click()
    page.wait_for_function('window.logStreams.length === 1')
    page.evaluate("window.logStreams[0].emit('open')")
    expect(page.get_by_text('实时连接正常', exact=True)).to_be_visible()
    page.evaluate("window.logStreams[0].emit('error')")
    expect(page.get_by_text('连接中断，正在重连…', exact=True)).to_be_visible()
    page.evaluate("window.logStreams[0].emit('open')")
    expect(page.get_by_text('实时连接正常', exact=True)).to_be_visible()
    page.locator('.section-nav [data-section="overview"]').click()
    assert page.evaluate('window.logStreams.every(stream => stream.closed)'), 'All streams must close when leaving logs'


def logs_keyboard(page, origin):
    state = fixtures(page)
    state['logs'] = '\n'.join(f'log entry {index}' for index in range(210))
    page.goto(origin + BASE + '#logs')
    rows = page.locator('.log-text')
    expect(rows).to_have_count(200)
    expect(rows.first).to_have_text('log entry 10')
    expect(rows.last).to_have_text('log entry 209')
    page.wait_for_function('window.logStreams.length === 1')
    at_bottom = """() => {
      const el = document.querySelector('[role="log"]');
      return el.scrollHeight > el.clientHeight && el.scrollHeight - el.clientHeight - el.scrollTop < 2;
    }"""
    page.wait_for_function(at_bottom)
    page.get_by_role('checkbox', name='自动滚动', exact=True).uncheck()
    log = page.get_by_role('log')
    log.focus()
    log.press('Home')
    page.wait_for_function('document.querySelector(\'[role="log"]\').scrollTop === 0')
    page.evaluate("window.logStreams[0].emit('message', 'log entry 210')")
    expect(rows.last).to_have_text('log entry 210')
    expect(rows.first).to_have_text('log entry 11')
    assert log.evaluate('(el) => el.scrollTop') == 0, 'Disabled auto-scroll should preserve the reading position'
    page.get_by_role('checkbox', name='自动滚动', exact=True).check()
    page.evaluate("window.logStreams[0].emit('message', 'log entry 211')")
    expect(rows.last).to_have_text('log entry 211')
    page.wait_for_function(at_bottom)


def mobile_density(page, origin):
    state = fixtures(page, local_count=2)
    state['status'].update(service='running', startup='follow', web_source='npm', authenticated=True)
    state['local'][:] = [release(1), release(0)]
    page.set_viewport_size({'width': 375, 'height': 740})
    nav = page.locator('.section-nav')

    def above_nav(target):
        expect(target).to_be_visible()
        box = target.bounding_box()
        assert box['y'] >= 0 and box['y'] + box['height'] <= nav.bounding_box()['y'], (
            f'{target} covered or below first screen', box, nav.bounding_box())

    page.goto(origin + BASE + '#configuration')
    expect(page.locator('.engine-row')).to_have_count(2)
    switch = page.get_by_role('button', name='切换到此版本')
    above_nav(switch)
    # Probe both edges of the 44px target, including the space outside the visible border.
    assert switch.evaluate('''el => {
      const rect = el.getBoundingClientRect();
      return [-21.5, 21.5].every(dy => document.elementFromPoint(
        rect.x + rect.width / 2, rect.y + rect.height / 2 + dy) === el);
    }'''), 'Version switch does not receive touches at both edges'
    nav.locator('[data-section="overview"]').click()
    above_nav(page.locator('.web-access-details summary'))
    nav.locator('[data-section="providers"]').click()
    above_nav(page.get_by_role('button', name='新增供应商', exact=True))
    expect(page.get_by_role('button', name='新增第一个供应商')).not_to_be_visible()
    for width in (375, 320):
        page.set_viewport_size({'width': width, 'height': 660})
        padding = page.evaluate('parseFloat(getComputedStyle(document.documentElement).scrollPaddingBottom)')
        assert padding >= max(80, 660 - nav.bounding_box()['y']), (width, padding)
        for selector, count in (('.theme-option', 3), ('.startup-options button', 2), ('.section-nav a', 5)):
            items = page.locator(selector)
            expect(items).to_have_count(count)
            boxes = items.evaluate_all('items => items.map(el => el.getBoundingClientRect().toJSON())')
            assert all(b['height'] >= 44 and b['width'] >= 44 and b['top'] == boxes[0]['top'] for b in boxes), boxes
        page.locator('.theme-option').last.click()
        expect(page.locator('html')).to_have_attribute('data-theme', 'dark')
        # Cards change instantly. The page and its controls must not retain light colors behind them.
        transitions = page.evaluate('''() => [...document.querySelectorAll('html,body,.section-nav a,.startup-options button')]
          .flatMap(el => el.getAnimations().filter(a => ['color', 'background-color'].includes(a.transitionProperty))
          .map(a => [el.tagName, a.transitionProperty, a.effect.getTiming().duration]))''')
        assert not transitions, transitions
        page.locator('.theme-option').first.click()
    nav.locator('[data-section="authorization"]').click()
    last = page.get_by_role('button', name='核对并新增工作区')
    last.wait_for()
    page.evaluate('window.scrollTo(0, document.documentElement.scrollHeight)')
    above_nav(last)
    state['status'].update(engine_installed=False, setup_completed=False, projects=[], service='stopped')
    page.goto(origin + BASE + '?setup#overview')
    guide = page.locator('.setup-guide')
    above_nav(guide.get_by_role('button', name='安装服务版本'))
    assert guide.bounding_box()['height'] < 660 * 0.4, 'Quick setup occupies too much of the narrow screen'


def mobile_layout(page, origin):
    state = fixtures(page)
    long_log = 'very-long-unbroken-log-content' * 15
    state['logs'] = f'2026-12-16 12:00:00 {long_log}\n2026-12-16 12:00:01 {long_log}\nshort message without timestamp\n'
    for scheme in ('light', 'dark'):
        page.emulate_media(color_scheme=scheme)
        for width in (320, 375, 768, 769, 1024, 1280):
            page.set_viewport_size({'width': width, 'height': 812})
            for section in ('logs', 'authorization', 'configuration', 'providers', 'overview'):
                page.goto(origin + BASE + '#' + section)
                page.locator('.card').first.wait_for()
                if section == 'logs':
                    expect(page.locator('.log-line')).to_have_count(2)
                    expect(page.locator('.log-text').last).to_have_text('short message without timestamp')
                    expect(page.locator('.log-repeat')).to_have_text('（重复 2 次）')
                    expect(page.get_by_role('log')).to_have_attribute('tabindex', '0')
                    assert page.get_by_role('log').evaluate('(el) => el.scrollWidth <= el.clientWidth'), f'Log content overflows at {width}'
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), f'{scheme}/{width}/{section} overflows'
    shots = ROOT / '.local-dev' / 'admin-ui'
    shots.mkdir(parents=True, exist_ok=True)
    page.set_viewport_size({'width': 375, 'height': 812})
    page.goto(origin + BASE + '#logs')
    page.locator('.log-line').first.wait_for()
    page.screenshot(path=str(shots / 'logs-mobile.png'), full_page=True)


def mobile_switch(page, origin):
    state = fixtures(page)
    state['status']['service'] = 'running'
    state['remote'][:] = [release(1), {**release(1), 'version': '2.10.1', 'id': '2.10.1-o1-node'},
                          {**release(1), 'runtime': 'native', 'id': '2.9.1-o1-native'}]
    requests = []
    page.route('**/api/engines/select', lambda route: requests.append(route))
    page.set_viewport_size({'width': 320, 'height': 660})
    page.goto(origin + BASE + '#configuration')
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.locator('.engine-version').first).to_have_text('2.10.1-o1-node')
    expect(page.locator('.engine-version').nth(1)).to_have_text('2.9.10')
    page.get_by_role('button', name='下一页').click()
    expect(page.locator('.engine-version')).to_have_text(['2.9.1', '2.9.1-o1-native', '2.9.0'])
    switch = page.get_by_role('button', name='切换到此版本')
    switch.click()
    dialog = page.get_by_role('dialog')
    expect(dialog.get_by_role('button', name='取消')).to_be_focused()
    expect(dialog).to_contain_text('2.9.0')
    expect(dialog).to_contain_text('2.9.1')
    assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth')
    page.keyboard.press('Escape')
    expect(dialog).not_to_be_visible()
    assert not requests
    switch.click()
    with page.expect_request('**/api/engines/select'):
        dialog.get_by_role('button', name='停止并切换').click()
    toast = page.locator('.engine-feedback')
    expect(toast).to_be_in_viewport(ratio=1)
    expect(toast.get_by_role('status')).to_contain_text('预检')
    expect(switch).to_be_disabled()
    request = requests.pop()
    choice = {'id': '2.9.1', 'restart_from': '2.9.0'}
    assert request.request.post_data_json == choice
    request.fulfill(status=409, json={'code': 'worktree_confirmation_required', 'affected_sessions': 2,
                                      'error': '有 2 个相关会话暂时无法打开。'})
    expect(dialog).to_contain_text('原服务已恢复')
    with page.expect_request('**/api/engines/select'):
        dialog.get_by_role('button', name='仍然切换').click()
    request = requests.pop()
    assert request.request.post_data_json == {**choice, 'confirm_worktree_loss': 2}
    request.fulfill(status=409, json={'error': '当前版本或运行状态已改变'})
    expect(toast.get_by_role('alert')).to_contain_text('已改变')
    expect(toast).to_be_in_viewport(ratio=1)
    toast.get_by_role('button', name='关闭提示').click()
    expect(toast).not_to_be_visible()
    switch.click()
    with page.expect_request('**/api/engines/select'):
        dialog.get_by_role('button', name='停止并切换').click()
    state['local'].reverse()
    state['local'].insert(0, state['local'].pop(-2))
    requests.pop().fulfill(status=204)
    expect(toast.get_by_role('status')).to_contain_text('已通过自检并启动')
    expect(toast).to_be_in_viewport(ratio=1)
    expect(page.locator('.engine-row').first).to_contain_text('使用中')
    page.locator('.section-nav [data-section="authorization"]').click()
    expect(toast).to_have_count(0)


def workspace_rows(page, origin):
    state = fixtures(page)
    paths = ['/vol2/1000/下载', '/vol2/1000/下载/KimiCode-for-fnOS', '/vol2/1000/项目/' + 'abc' * 35,
             '/vol2/1000/下载/project', '/vol2/1000/知识库/多语言目录', PROJECT]
    state['status']['projects'] = [{'path': path, 'authorized': i != 3, 'writable': i != 4}
                                   for i, path in enumerate(paths)]
    page.goto(origin + BASE + '#authorization')
    rows = page.locator('.workspace-row')
    expect(rows.locator('code')).to_have_text(paths)
    for width in (320, 390, 768, 920, 1280):
        page.set_viewport_size({'width': width, 'height': 812})
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        boxes = rows.evaluate_all('''rows => rows.map(row => {
          const box = el => el.getBoundingClientRect().toJSON();
          return [box(row.querySelector('code')), box(row.querySelector('.workspace-state')),
                  box(row.querySelector('button:last-child'))];
        })''')
        for code, status, remove in boxes:
            assert abs(status['x'] - boxes[0][1]['x']) < 1 and abs(remove['right'] - boxes[0][2]['right']) < 1
            assert remove['height'] >= 44 and remove['top'] <= status['top'] < remove['bottom']
            if width <= 768:
                assert code['bottom'] <= remove['top']
            else:
                assert code['right'] <= status['left']
    expect(rows.nth(3).get_by_role('button', name='重新授权 ' + paths[3], exact=True)).to_be_visible()
    page.set_viewport_size({'width': 320, 'height': 660})
    rows.last.get_by_role('button', name='移除授权').click()
    expect(page.get_by_role('dialog')).to_contain_text(paths[-1])
    page.keyboard.press('Escape')
    expect(rows).to_have_count(len(paths))


CASES = [navigation, device_navigation, pagination, pagination_boundaries, catalog_failure,
         adaptation_failure, mobile_switch, workspace_rows, stale_logs, rapid_logs_navigation,
         logs_error_recovery, logs_keyboard, mobile_density, mobile_layout]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--case', choices=[case.__name__ for case in CASES])
    parser.add_argument('--chromium', default='/usr/bin/chromium')
    args = parser.parse_args()
    if not (ROOT / 'web' / 'dist' / 'index.html').is_file():
        parser.error('Build web/dist before running the UI regressions')
    handler = functools.partial(Handler, directory=str(ROOT / 'web' / 'dist'))
    server = ThreadingHTTPServer(('127.0.0.1', 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    failed = []
    try:
        with sync_playwright() as tool:
            browser = tool.chromium.launch(executable_path=args.chromium, headless=True, args=['--no-sandbox'])
            for case in CASES:
                if args.case and case.__name__ != args.case:
                    continue
                context = browser.new_context(viewport={'width': 1280, 'height': 812})
                page = context.new_page()
                page.set_default_timeout(5000)
                errors = []
                page.on('pageerror', lambda error: errors.append(str(error)))
                try:
                    case(page, f'http://127.0.0.1:{server.server_port}')
                    assert not errors, errors
                    print(f'PASS {case.__name__}', flush=True)
                except Exception as error:
                    failed.append(case.__name__)
                    print(f'FAIL {case.__name__}\n{error}', flush=True)
                finally:
                    context.close()
            browser.close()
    finally:
        server.shutdown()
        server.server_close()
        thread.join()
    if failed:
        raise SystemExit(f'Failed management UI regressions: {", ".join(failed)}')


if __name__ == '__main__':
    main()
