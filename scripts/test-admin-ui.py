#!/usr/bin/env python3
"""Run management UI regressions against web/dist with isolated API fixtures.

Requires Python Playwright and Chromium. Does not contact a NAS or model provider.
Build the management UI before running this script.
"""
import argparse
import functools
import json
import re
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
             'pending_logs': [], 'catalog_error': False, 'status_error': False,
             'status': {**STATUS}, 'local': local, 'remote': remote}

    def api(route):
        path = urlsplit(route.request.url).path.removeprefix(BASE + 'api')
        query = parse_qs(urlsplit(route.request.url).query)
        offset = int(query.get('offset', ['0'])[0])
        if path == '/status':
            if state['status_error']:
                route.fulfill(status=503, content_type='application/json', body='{"error":"status fixture unavailable"}')
                return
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


def engine_o2_coexistence(page, origin):
    state = fixtures(page, local_count=1)
    installed_o1 = {'id': '2.11.0-o1-node', 'version': '2.11.0', 'runtime': 'node',
                    'adaptation': 'fnos-worktree-v1', 'source': 'official', 'download_source': 'npmmirror'}
    state['local'][:] = [installed_o1]
    state['remote'][:] = [{'id': '2.11.0-o2-node', 'version': '2.11.0', 'runtime': 'node',
                           'source': 'official', 'installed': False}]
    downloads = []
    def download_body(route):
        downloads.append(json.loads(route.request.post_data))
        route.fulfill(status=503, json={'error': 'download body recorded'})
    page.route('**/api/engines/download', download_body)
    page.goto(origin + BASE + '#configuration')
    page.get_by_role('button', name='检查官方更新', exact=True).click()
    expect(page.locator('.engine-version')).to_have_text(['2.11.0-o1-node', '2.11.0-o2-node'])
    old_row = page.locator('.engine-row').filter(has_text='2.11.0-o1-node')
    new_row = page.locator('.engine-row').filter(has_text='2.11.0-o2-node')
    expect(old_row).to_contain_text('使用中')
    expect(old_row.get_by_role('button', name='切换到此版本')).to_have_count(0)
    download = new_row.get_by_role('button', name='下载 2.11.0-o2-node', exact=True)
    expect(download).to_be_enabled()
    download.click()
    expect(page.get_by_role('alert')).to_contain_text('download body recorded')
    assert downloads == [{'id': '2.11.0-o2-node', 'download_source': 'npmjs'}], downloads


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
            f'{target} covered by bottom nav or out of view', box, nav.bounding_box())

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
    # Below-fold controls inside later cards must land clear above the fixed nav once scrolled into view.
    nav.locator('[data-section="overview"]').click()
    summary = page.locator('.web-access-details summary')
    summary.scroll_into_view_if_needed()
    above_nav(summary)
    nav.locator('[data-section="providers"]').click()
    add_button = page.get_by_role('button', name='新增供应商', exact=True)
    add_button.scroll_into_view_if_needed()
    above_nav(add_button)
    expect(page.get_by_role('button', name='新增第一个供应商')).not_to_be_visible()
    for width in (375, 320):
        page.set_viewport_size({'width': width, 'height': 660})
        padding = page.evaluate('parseFloat(getComputedStyle(document.documentElement).scrollPaddingBottom)')
        assert padding >= max(80, 660 - nav.bounding_box()['y']), (width, padding)
        theme_options = 'label.theme-option:has(input[name="theme"])'
        for selector, count in ((theme_options, 3), ('label.theme-option:has(input[name="ui-style"])', 2),
                                ('label.theme-option:has(input[name="ui-locale"])', 2),
                                ('.startup-options button', 2), ('.section-nav a', 5)):
            items = page.locator(selector)
            expect(items).to_have_count(count)
            boxes = items.evaluate_all('items => items.map(el => el.getBoundingClientRect().toJSON())')
            assert all(b['height'] >= 44 and b['width'] >= 44 and b['top'] == boxes[0]['top'] for b in boxes), (width, selector, boxes)
        page.locator(theme_options).last.click()
        expect(page.locator('html')).to_have_attribute('data-theme', 'dark')
        # Cards change instantly. The page and its controls must not retain light colors behind them.
        transitions = page.evaluate('''() => [...document.querySelectorAll('html,body,.section-nav a,.startup-options button')]
          .flatMap(el => el.getAnimations().filter(a => ['color', 'background-color'].includes(a.transitionProperty))
          .map(a => [el.tagName, a.transitionProperty, a.effect.getTiming().duration]))''')
        assert not transitions, transitions
        page.locator(theme_options).first.click()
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


def mobile_safe_area(page, origin):
    state = fixtures(page, local_count=2)
    state['status'].update(service='running', startup='follow', web_source='npm', authenticated=True)
    cdp = page.context.new_cdp_session(page)
    insets = {'top': 0, 'left': 0, 'bottom': 34, 'right': 0}
    page.goto(origin + BASE + '#overview')
    page.locator('.card').first.wait_for()
    for style in ('miuix', 'fnos'):
        page.evaluate(f"localStorage.setItem('kimicode.uistyle', '{style}'); localStorage.setItem('kimicode.locale', 'zh-CN')")
        for width, height in ((390, 844), (320, 660)):
            page.set_viewport_size({'width': width, 'height': height})
            cdp.send('Emulation.setSafeAreaInsetsOverride', {'insets': insets})
            page.goto(origin + BASE + '#providers')
            page.locator('.card').first.wait_for()
            probe_height = page.evaluate('''() => {
              const probe = document.createElement('div');
              probe.style.height = 'env(safe-area-inset-bottom, 0px)';
              document.body.appendChild(probe);
              const h = probe.getBoundingClientRect().height;
              probe.remove();
              return h;
            }''')
            assert abs(probe_height - 34) < 0.5, (style, width, 'safe-area probe', probe_height)
            # iOS touch on a link leaves DOM focus on body, so programmatic heading focus matches :focus-visible.
            page.locator('.section-nav [data-section="overview"]').evaluate('el => el.click()')
            expect(page.locator('.page-header h1')).to_have_text('服务概览')
            focus = page.locator('.page-header h1').evaluate('''el => ({
              focused: document.activeElement === el,
              focusVisible: el.matches(':focus-visible'),
              outlineStyle: getComputedStyle(el).outlineStyle,
            })''')
            assert focus['focused'] and focus['focusVisible'] and focus['outlineStyle'] == 'none', (style, width, focus)
            metrics = page.evaluate('''() => {
              const r = document.querySelector('.section-nav').getBoundingClientRect();
              const links = [...document.querySelectorAll('.section-nav a')].map(a => {
                const b = a.getBoundingClientRect();
                return {left: b.left, right: b.right, top: b.top, bottom: b.bottom, width: b.width, height: b.height};
              });
              const btn = document.querySelector('.page-header .header-actions .btn-outline:last-of-type') || document.querySelector('.page-header > .btn-outline');
              return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, links, innerWidth,
                scrollPaddingBottom: parseFloat(getComputedStyle(document.documentElement).scrollPaddingBottom),
                btnBg: btn ? getComputedStyle(btn).backgroundColor : null,
                bodyBg: getComputedStyle(document.body).backgroundColor,
                scrollWidth: document.documentElement.scrollWidth};
            }''')
            assert metrics['scrollWidth'] <= width, (style, width, metrics['scrollWidth'])
            links = metrics['links']
            assert len(links) == 5, links
            assert all(l['height'] >= 44 and l['width'] >= 44 for l in links), (style, width, links)
            assert all(abs(l['top'] - links[0]['top']) < 1 for l in links), (style, width, links)
            assert all(metrics['top'] - 1 <= l['top'] and l['bottom'] <= metrics['bottom'] + 1
                       and metrics['left'] - 1 <= l['left'] and l['right'] <= metrics['right'] + 1 for l in links), (style, width, metrics)
            assert metrics['bottom'] <= height + 1 and metrics['top'] >= 0, (style, width, metrics)
            assert metrics['scrollPaddingBottom'] >= max(80, height - metrics['top']), (style, width, metrics)
            if style == 'miuix':
                assert abs((height - metrics['bottom']) - 36) < 1, (style, width, 'nav bottom offset', metrics)
                assert 4 <= metrics['bottom'] - links[0]['bottom'] <= 12, (style, width, 'capsule bottom padding', metrics)
                assert metrics['btnBg'] not in (None, 'rgba(0, 0, 0, 0)') and metrics['btnBg'] != metrics['bodyBg'], metrics
            page.evaluate('window.scrollTo(0, document.documentElement.scrollHeight)')
            clearance = page.evaluate('''() => {
              const nav = document.querySelector('.section-nav').getBoundingClientRect();
              const cards = [...document.querySelectorAll('.main-content .card')].filter(el => el.getClientRects().length);
              return nav.top - cards[cards.length - 1].getBoundingClientRect().bottom;
            }''')
            assert clearance >= 0, (style, width, 'last card covered by nav at scroll bottom', clearance)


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


def workspace_rows(page, origin, style=None):
    state = fixtures(page)
    if style:
        page.add_init_script(f"localStorage.setItem('kimicode.uistyle', '{style}')")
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


def fnos_native_appearance(page, origin):
    fixtures(page)
    page.goto(origin + BASE + '#providers')
    page.get_by_role('heading', name='高级配置', exact=True).wait_for()
    page.locator('label:has(input[name="ui-style"][value="fnos"])').click()
    expect(page.locator('html')).to_have_attribute('data-ui-style', 'fnos')

    for scheme in ('light', 'dark'):
        page.locator(f'label:has(input[name="theme"][value="{scheme}"])').click()
        expect(page.locator('html')).to_have_attribute('data-theme', scheme)
        tokens = page.evaluate("""() => {
          const s = getComputedStyle(document.documentElement);
          return ['--primary', '--primary-fill', '--primary-soft', '--bg-glow']
            .map(name => [name, s.getPropertyValue(name).trim()]);
        }""")
        values = dict(tokens)
        assert values['--primary'] == '#1783ff', values
        assert values['--primary-soft'].lower() in ('#e8f3ff', 'rgba(23, 131, 255, 0.16)', 'rgba(23, 131, 255, .16)'), values
        assert values['--bg-glow'] == 'none', values
        page.mouse.move(1200, 800)
        page.wait_for_timeout(250)
        primary_bg = page.locator('.btn-primary').first.evaluate('el => getComputedStyle(el).backgroundColor')
        assert primary_bg == 'rgb(13, 110, 230)', primary_bg

    page.locator('label:has(input[name="theme"][value="light"])').click()
    page.set_viewport_size({'width': 1440, 'height': 960})
    page.goto(origin + BASE + '#overview')
    page.get_by_role('heading', name='服务概览', exact=True).wait_for()
    nav = page.locator('.section-nav')
    nav_box = nav.bounding_box()
    assert abs(nav_box['x']) < 1 and abs(nav_box['width'] - 216) < 1, nav_box
    assert nav.evaluate('el => getComputedStyle(el).borderRadius') == '0px'
    page.locator('.page-header h1').evaluate('el => el.focus()')
    assert page.locator('.page-header h1').evaluate('el => getComputedStyle(el).outlineStyle') == 'none'
    assert page.locator('#overview').evaluate('el => getComputedStyle(el).borderRadius') == '12px'
    expect(page.locator('html')).to_have_attribute('data-ui-style', 'fnos')
    link_boxes = nav.locator('a').evaluate_all('items => items.map(el => el.getBoundingClientRect().toJSON())')
    assert len(link_boxes) == 5 and all(b['bottom'] <= nav_box['height'] + 1 for b in link_boxes)

    contrast_js = """() => {
      const parse = value => (value.match(/[\\d.]+/g) || []).slice(0, 3).map(Number);
      const lum = rgb => rgb.map(v => v / 255).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4)
        .reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
      const ratio = (a, b) => { const [x, y] = [lum(parse(a)), lum(parse(b))].sort((p, q) => q - p); return (x + .05) / (y + .05); };
      return [...document.querySelectorAll('.card-note, .info-label, .btn-primary:not(:disabled)')]
        .filter(el => el.getClientRects().length && !el.closest('.sr-only')).slice(0, 30).map(el => {
          const style = getComputedStyle(el);
          let surface = style.backgroundColor;
          for (let node = el.parentElement; surface === 'rgba(0, 0, 0, 0)' || surface === 'transparent'; node = node?.parentElement) {
            surface = node ? getComputedStyle(node).backgroundColor : 'rgb(255,255,255)';
          }
          return { text: el.textContent.trim().slice(0, 20), ratio: ratio(style.color, surface) };
        });
    }"""
    for scheme in ('light', 'dark'):
        page.evaluate(f"localStorage.setItem('kimicode.theme', '{scheme}')")
        page.goto(origin + BASE + '#overview')
        page.reload()
        expect(page.locator('html')).to_have_attribute('data-theme', scheme)
        for width in (320, 375, 768, 769, 1280):
            page.set_viewport_size({'width': width, 'height': 812})
            for section in ('overview', 'configuration', 'authorization', 'providers', 'logs'):
                page.goto(origin + BASE + '#' + section)
                page.locator('.card, .setup-guide').first.wait_for()
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (scheme, width, section)
        page.set_viewport_size({'width': 375, 'height': 812})
        page.goto(origin + BASE + '#overview')
        page.locator('.card').first.wait_for()
        failures = [row for row in page.evaluate(contrast_js) if row['ratio'] < 4.5]
        assert not failures, (scheme, failures)
        nav_box = nav.bounding_box()
        link_boxes = nav.locator('a').evaluate_all('items => items.map(el => el.getBoundingClientRect().toJSON())')
        assert len(link_boxes) == 5 and all(abs(b['top'] - link_boxes[0]['top']) < 1 for b in link_boxes), link_boxes
        assert all(b['bottom'] <= nav_box['y'] + nav_box['height'] + 1 for b in link_boxes)
        assert nav_box['y'] + nav_box['height'] <= 813, nav_box
        assert page.evaluate('parseFloat(getComputedStyle(document.documentElement).scrollPaddingBottom)') >= 80

    page.evaluate("localStorage.setItem('kimicode.locale', 'en')")
    page.set_viewport_size({'width': 320, 'height': 660})
    page.goto(origin + BASE + '#overview')
    page.locator('.card').first.wait_for()
    link_boxes = nav.locator('a').evaluate_all('items => items.map(el => el.getBoundingClientRect().toJSON())')
    assert len(link_boxes) == 5 and all(abs(b['top'] - link_boxes[0]['top']) < 1 for b in link_boxes), link_boxes
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')

    page.evaluate("localStorage.setItem('kimicode.uistyle', 'miuix'); localStorage.setItem('kimicode.locale', 'zh-CN')")
    page.set_viewport_size({'width': 1280, 'height': 812})
    page.goto(origin + BASE + '#overview')
    page.reload()
    page.locator('.card').first.wait_for()
    expect(page.locator('html')).to_have_attribute('data-ui-style', 'miuix')
    assert nav.evaluate('el => getComputedStyle(el).borderRadius') != '0px'


def fnos_workspace_rows(page, origin):
    workspace_rows(page, origin, 'fnos')


def runtime_health(page, origin):
    state = fixtures(page)
    state['status'].update(service='running', workspace_available=True, web_source='npm', authenticated=True)
    page.goto(origin + BASE + '#overview')
    page.get_by_role('heading', name='服务概览', exact=True).wait_for()
    health_box = page.get_by_test_id('runtime-health')
    enter_link = page.get_by_role('link', name='进入工作台', exact=True)
    stop_button = page.get_by_role('button', name='停止服务', exact=True)

    def push_health(health):
        if health is None:
            state['status'].pop('health', None)
        else:
            state['status']['health'] = health
        page.get_by_role('button', name='刷新状态', exact=True).click()

    # 旧后端缺 health 字段与完全正常态均不额外插入告警条，服务入口与停止保持可用。
    push_health(None)
    expect(health_box).to_have_count(0)
    expect(enter_link).to_be_visible()
    expect(stop_button).to_be_enabled()

    dot_colors = []
    levels = [
        ({'level': 'ok', 'transient_failed': True, 'failures': 1, 'duration_seconds': 3,
          'reason': 'probe_timeout', 'http_status': None}, 'ok', '最近探测未通过', '已持续 3 秒'),
        ({'level': 'slow', 'transient_failed': True, 'failures': 4, 'duration_seconds': 16,
          'reason': 'request_timeout', 'http_status': None}, 'slow', '响应缓慢', '已持续 16 秒'),
        ({'level': 'unresponsive', 'transient_failed': True, 'failures': 13, 'duration_seconds': 65,
          'reason': 'http_status', 'http_status': 503}, 'unresponsive', '持续无响应', 'HTTP 503'),
        ({'level': 'stalled', 'transient_failed': True, 'failures': 39, 'duration_seconds': 195,
          'reason': 'connect_failed', 'http_status': None}, 'stalled', '长时间无响应', '已持续 3 分 15 秒'),
    ]
    for payload, level, title, detail in levels:
        push_health(payload)
        expect(health_box).to_have_attribute('data-level', level)
        expect(health_box).to_contain_text(title)
        expect(health_box).to_contain_text(detail)
        expect(page.locator('.status-head')).to_contain_text('运行中')
        expect(enter_link).to_be_visible()
        expect(stop_button).to_be_enabled()
        expect(page.get_by_role('alert')).to_have_count(0)
        dot_colors.append(health_box.locator('.health-dot').evaluate('el => getComputedStyle(el).backgroundColor'))
    assert len(set(dot_colors)) == 4, dot_colors
    expect(health_box).to_contain_text('手动重启')
    expect(health_box).to_contain_text('停止服务')
    expect(health_box).to_contain_text('启动服务')

    # 一次成功恢复后清零隐藏，服务状态始终未被健康告警改写。
    push_health({'level': 'ok', 'transient_failed': False, 'failures': 0,
                 'duration_seconds': 0, 'reason': None, 'http_status': None})
    expect(health_box).to_have_count(0)
    expect(enter_link).to_be_visible()

    # 非运行态隐藏残留告警；/status HTTP 失败仍走原 statusError 而不显示旧健康告警。
    push_health({'level': 'stalled', 'transient_failed': True, 'failures': 5,
                 'duration_seconds': 300, 'reason': 'connect_failed', 'http_status': None})
    expect(health_box).to_be_visible()
    state['status']['service'] = 'stopped'
    page.get_by_role('button', name='刷新状态', exact=True).click()
    expect(health_box).to_have_count(0)
    state['status']['service'] = 'running'
    state['status_error'] = True
    page.get_by_role('button', name='刷新状态', exact=True).click()
    expect(page.get_by_role('alert')).to_be_visible()
    expect(health_box).to_have_count(0)
    state['status_error'] = False
    page.get_by_role('button', name='重试', exact=True).click()
    expect(health_box).to_be_visible()

    contrast_js = """() => {
      const effectiveBg = el => {
        const layers = [];
        for (let node = el; node; node = node.parentElement) {
          const m = (getComputedStyle(node).backgroundColor.match(/[\\d.]+/g) || []).map(Number);
          if (!m.length) continue;
          const a = m.length === 4 ? m[3] : 1;
          if (a > 0) layers.push({ m: m.slice(0, 3), a });
          if (a === 1) break;
        }
        let out = [255, 255, 255];
        for (let i = layers.length - 1; i >= 0; i--) {
          out = out.map((v, j) => layers[i].m[j] * layers[i].a + v * (1 - layers[i].a));
        }
        return out;
      };
      const lin = c => { c /= 255; return c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4; };
      const lum = rgb => rgb.reduce((sum, c, i) => sum + lin(c) * [.2126, .7152, .0722][i], 0);
      const ratio = (a, b) => { const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p); return (x + .05) / (y + .05); };
      return [...document.querySelectorAll('.health-title, .health-advice, .health-reason, .health-meta span')]
        .filter(el => el.getClientRects().length)
        .map(el => ({ text: el.textContent, ratio: ratio(getComputedStyle(el).color.match(/[\\d.]+/g).map(Number), effectiveBg(el)) }));
    }"""
    for style in ('miuix', 'fnos'):
        for scheme in ('light', 'dark'):
            page.evaluate(f"localStorage.setItem('kimicode.uistyle', '{style}'); localStorage.setItem('kimicode.theme', '{scheme}')")
            page.reload()
            expect(health_box).to_be_visible()
            failures = [row for row in page.evaluate(contrast_js) if row['ratio'] < 4.5]
            assert not failures, (style, scheme, failures)
            for width in (320, 375, 768, 1280):
                page.set_viewport_size({'width': width, 'height': 812})
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (style, scheme, width)

    page.evaluate("localStorage.setItem('kimicode.locale', 'en')")
    page.set_viewport_size({'width': 320, 'height': 812})
    page.reload()
    expect(health_box).to_contain_text('Unresponsive for a long time')
    expect(health_box).to_contain_text('Stop service')
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')


def runtime_metrics(page, origin):
    state = fixtures(page)
    metrics = {'pid': 4242, 'uptime_s': 3725, 'cpu_ticks': 1000, 'mem_kb': 1536, 'clk_tck': 100}
    state['status'].update(service='running', startup='follow', web_source='npm',
                           authenticated=True, metrics=dict(metrics))
    grid = page.locator('dl.stat-grid')
    labels = grid.locator('.stat-label')
    values = grid.locator('.stat-value')
    refresh_button = page.get_by_role('button', name='刷新状态', exact=True)

    def refresh():
        refresh_button.click()

    def push(**changes):
        metrics.update(changes)
        state['status']['metrics'] = dict(metrics)
        refresh()

    page.goto(origin + BASE + '#overview')
    page.get_by_role('heading', name='服务概览', exact=True).wait_for()
    expect(grid).to_be_visible()
    expect(grid).to_have_attribute('aria-label', '运行指标')
    expect(labels).to_have_text(['CPU 使用率', '内存占用', '进程 PID', '运行时长'])
    # 首次采样没有前值，CPU 占用只能是占位符；其余三项直接取自 /status 的 metrics。
    expect(values).to_have_text(['—', '1.5 MB', '4242', '01:02:05'])

    # 同一进程、滴答差为 0：CPU 恒为 0.0%，与两次采样的墙钟间隔无关。
    page.wait_for_timeout(700)
    push(uptime_s=3726)
    expect(values).to_have_text(['0.0%', '1.5 MB', '4242', '01:02:06'])

    # 滴答增长后按 (滴答差 / clk_tck) / 墙钟差 换算百分比，内存与时长跟随新采样。
    page.wait_for_timeout(700)
    push(cpu_ticks=1035, mem_kb=2097152)
    expect(values.nth(1)).to_have_text('2.00 GB')
    cpu_text = values.nth(0).inner_text().strip()
    assert re.fullmatch(r'\d+\.\d%', cpu_text), cpu_text
    assert float(cpu_text[:-1]) > 0, cpu_text

    # 进程更换后旧样本作废，CPU 回到占位符，PID、内存与时长跟随新进程。
    page.wait_for_timeout(700)
    push(pid=5150, uptime_s=59, cpu_ticks=4000, mem_kb=512)
    expect(values).to_have_text(['—', '512 KB', '5150', '00:00:59'])

    # 停止服务后不再显示运行监控。
    state['status']['service'] = 'stopped'
    refresh()
    expect(grid).to_have_count(0)
    expect(page.locator('.status-head')).to_contain_text('已停止')

    # 运行中但后端没给 metrics，或字段非法（缺 pid）时同样不显示。
    state['status']['service'] = 'running'
    state['status']['metrics'] = None
    refresh()
    expect(grid).to_have_count(0)
    state['status']['metrics'] = {'uptime_s': 10, 'cpu_ticks': 5, 'mem_kb': 2048, 'clk_tck': 100}
    refresh()
    expect(grid).to_have_count(0)
    state['status']['metrics'] = dict(metrics)
    refresh()
    expect(grid).to_be_visible()
    expect(values.nth(2)).to_have_text('5150')

    # 窄屏不溢出：两种界面风格 × 深浅色，四块指标都落在服务卡片内。
    for style in ('miuix', 'fnos'):
        for scheme in ('light', 'dark'):
            page.evaluate(f"localStorage.setItem('kimicode.uistyle', '{style}'); localStorage.setItem('kimicode.theme', '{scheme}')")
            for width in (320, 375, 390):
                page.set_viewport_size({'width': width, 'height': 812})
                page.goto(origin + BASE + '#overview')
                page.reload()
                page.locator('#overview').wait_for()
                expect(grid).to_be_visible()
                expect(labels).to_have_count(4)
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (style, scheme, width)
                assert grid.evaluate('el => el.scrollWidth <= el.clientWidth'), (style, scheme, width)
                card = page.locator('#overview').bounding_box()
                tiles = grid.locator('.stat').evaluate_all('items => items.map(el => el.getBoundingClientRect().toJSON())')
                assert len(tiles) == 4, (style, scheme, width, tiles)
                assert all(b['width'] > 0 and b['height'] > 0 for b in tiles), (style, scheme, width, tiles)
                assert all(b['left'] >= card['x'] - 1 and b['right'] <= card['x'] + card['width'] + 1
                           and b['right'] <= width + 1 for b in tiles), (style, scheme, width, tiles, card)

    # 英文界面同样四块指标；外观里的风格名中文为「飞牛」、英文为 fnOS。
    page.evaluate("localStorage.setItem('kimicode.locale', 'en'); localStorage.setItem('kimicode.uistyle', 'fnos'); localStorage.setItem('kimicode.theme', 'light')")
    page.set_viewport_size({'width': 320, 'height': 812})
    page.goto(origin + BASE + '#overview')
    page.reload()
    expect(grid).to_have_attribute('aria-label', 'Runtime metrics')
    expect(labels).to_have_text(['CPU usage', 'Memory', 'Process PID', 'Uptime'])
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.goto(origin + BASE + '#providers')
    page.reload()
    fnos_option = page.locator('label.theme-option:has(input[name="ui-style"][value="fnos"]) strong')
    expect(fnos_option).to_have_text('fnOS')
    page.evaluate("localStorage.setItem('kimicode.locale', 'zh-CN')")
    page.reload()
    expect(fnos_option).to_have_text('飞牛')


def mobile_density_o1_o2(page, origin):
    o1 = {'id': '2.11.0-o1-node', 'version': '2.11.0', 'runtime': 'node', 'source': 'official',
          'adaptation': 'fnos-worktree-v1', 'download_source': 'npmjs'}
    o2 = {'id': '2.11.0-o2-node', 'version': '2.11.0', 'runtime': 'node', 'source': 'official',
          'adaptation': 'fnos-worktree-v1', 'download_source': 'npmmirror'}
    state = fixtures(page, local_count=2)
    state['status'].update(service='running', startup='follow', web_source='npm',
                           authenticated=True, kimi_version='2.11.0')
    state['local'][:] = [o1, o2]
    page.set_viewport_size({'width': 375, 'height': 740})
    nav = page.locator('.section-nav')
    switch = page.get_by_role('button', name='切换到此版本', exact=True)
    brief = page.locator('#engine-install-form-help')
    detail = page.locator('#engine-install-help')
    engine_list = page.locator('.engine-list')

    def assert_layout():
        expect(page.locator('.engine-row')).to_have_count(2)
        assert page.locator('.engine-row').nth(0).locator('.engine-version').inner_text() == '2.11.0-o1-node'
        assert page.locator('.engine-row').nth(1).locator('.engine-version').inner_text() == '2.11.0-o2-node'
        expect(page.locator('.engine-row').nth(0)).to_contain_text('旧适配 · 原条目保留')
        expect(page.locator('.engine-row').nth(1)).to_contain_text('新适配 · 执行器握手最长 60 秒')
        expect(switch).to_have_count(1)
        expect(switch).to_be_visible()
        box = switch.bounding_box()
        nav_box = nav.bounding_box()
        assert box['y'] >= 0 and box['y'] + box['height'] <= nav_box['y'], (box, nav_box)
        assert box['x'] >= 0 and box['x'] + box['width'] <= 375, box
        assert switch.evaluate('''el => {
          const rect = el.getBoundingClientRect();
          return [-21.5, 0, 21.5].every(dy => document.elementFromPoint(
            rect.x + rect.width / 2, rect.y + rect.height / 2 + dy) === el);
        }'''), 'Version switch touch target is covered at 375x740'
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'Horizontal overflow at 375px'
        expect(brief).to_contain_text('npm 官方')
        brief_metrics = brief.evaluate('''el => ({height: el.getBoundingClientRect().height,
          line: parseFloat(getComputedStyle(el).lineHeight)})''')
        assert brief_metrics['height'] <= brief_metrics['line'] * 2.2, brief_metrics
        expect(detail).to_be_visible()
        expect(detail).to_contain_text('60 秒')
        expect(detail).to_contain_text('2.11.0-o1-node')
        expect(detail).to_contain_text('手动切换')
        list_box = engine_list.bounding_box()
        detail_box = detail.bounding_box()
        assert detail_box['y'] >= list_box['y'] + list_box['height'] - 1, (list_box, detail_box)

    page.goto(origin + BASE + '#configuration')
    assert_layout()
    state['local'][:] = [o2, o1]
    page.reload()
    assert_layout()


CASES = [navigation, device_navigation, pagination, pagination_boundaries, catalog_failure,
         adaptation_failure, engine_o2_coexistence, mobile_switch, workspace_rows, stale_logs, rapid_logs_navigation,
         logs_error_recovery, logs_keyboard, mobile_density, mobile_safe_area, mobile_layout, fnos_native_appearance,
         fnos_workspace_rows, runtime_health, runtime_metrics, mobile_density_o1_o2]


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
                context = browser.new_context(viewport={'width': 1280, 'height': 812}, locale='zh-CN')
                context.add_init_script("if (!localStorage.getItem('kimicode.locale')) localStorage.setItem('kimicode.locale', 'zh-CN')")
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
