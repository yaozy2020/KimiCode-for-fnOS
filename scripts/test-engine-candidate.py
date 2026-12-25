"""Exercise an audited FPK through the official online engine scenario via the management API and Chromium."""
import argparse
from contextlib import closing, contextmanager
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import selectors
import shutil
import socket
import subprocess
import tarfile
import tempfile
import threading
import time
from getpass import getpass
import sys
from urllib.parse import parse_qs, urlencode, urlsplit
from playwright.sync_api import sync_playwright
import websocket

HEADERS = {'X-Trim-Userid':'1000','X-Trim-Isadmin':'true','X-Trim-Username':'candidate'}
HOLD_SECONDS = 40
PLUGIN_VERSION = 'v' + json.loads((Path(__file__).resolve().parents[1] / 'web/public/plugins/fnos/manifest.json').read_text())['version']
SCREENSHOTS = Path(os.environ.get('FPK_SCREENSHOTS', Path(__file__).resolve().parent / 'out/screenshots'))

# The welcome-page hold mirrors the device-reported failure: after opening the
# workbench the page must keep exactly one persistent daemon WebSocket alive
# for the whole hold, answer every heartbeat ping with a pong, and show no
# connection warning toast, socket error, abnormal close, or failed REST call.
# Chromium does not apply extra HTTP headers to WebSocket handshakes, so the
# page runs behind a loopback proxy that injects the test X-Trim-* identity
# headers into both HTTP requests and the upgrade, standing in for the fnOS
# unified gateway without touching production auth.
WELCOME_WARNING_JS=("() => (document.body ? document.body.innerText : '')"
                    ".split('\\n').filter(line => ['实时连接出错','WebSocket error',"
                    "'Realtime connection error','KIMI_CODE_GLOBAL_SEARCH','KIMI_CODE_SEARCH_'].some(word => line.includes(word))).slice(0, 4)")


def launch_browser(playwright, **kwargs):
    # Admin selectors in these suites target the zh-CN UI. Playwright creates
    # fresh contexts with an en-US default even when Chromium is launched with
    # --lang=zh-CN, so pin the context locale unless a test overrides it.
    args = kwargs.pop('args', ['--no-sandbox', '--lang=zh-CN'])
    executable = os.environ.get('CHROMIUM_BIN', '/usr/bin/chromium')
    for attempt in range(3):
        try:
            browser = playwright.chromium.launch(executable_path=executable, args=args, **kwargs)
            break
        except Exception:
            if attempt == 2:
                raise
            time.sleep(0.4)
    for method_name in ('new_page', 'new_context'):
        original = getattr(browser, method_name)
        def localized(*args, _original=original, **call_kwargs):
            call_kwargs.setdefault('locale', 'zh-CN')
            return _original(*args, **call_kwargs)
        setattr(browser, method_name, localized)
    return browser


def sanitize(text):
    # Assertion messages must never carry credential-shaped material or full
    # URL queries; long opaque strings and bearer values are redacted first.
    if not isinstance(text,str):return str(text)
    text=re.sub('bearer\\.[A-Za-z0-9._\\-]+','bearer.<redacted>',text,flags=re.I)
    return re.sub('[A-Za-z0-9_\\-]{28,}','<redacted>',text)[:240]


def color_channels(value):
    if not isinstance(value,str):return value
    value=value.strip()
    if value.startswith('#'):
        digits=value[1:]
        if len(digits)==3:digits=''.join(char*2 for char in digits)
        assert len(digits) in (6,8),value
        return tuple(int(digits[index:index+2],16) for index in (0,2,4))+(int(digits[6:8],16)/255 if len(digits)==8 else 1.0,)
    match=re.fullmatch(r'rgba?\(([^)]+)\)',value)
    assert match,value
    parts=[part.strip() for part in match[1].split(',')]
    assert len(parts) in (3,4),value
    return tuple(float(part) for part in parts[:3])+(float(parts[3]) if len(parts)==4 else 1.0,)


def composite_color(front,back):
    front,back=color_channels(front),color_channels(back)
    assert back[3]==1,(front,back)
    return tuple(front[index]*front[3]+back[index]*(1-front[3]) for index in range(3))+(1.0,)


def contrast_ratio(front,back):
    front,back=color_channels(front),color_channels(back)
    front=composite_color(front,back)
    def luminance(channels):
        def linear(channel):
            channel/=255
            return channel/12.92 if channel<=.04045 else ((channel+.055)/1.055)**2.4
        return sum(weight*linear(channel) for weight,channel in zip((.2126,.7152,.0722),channels[:3]))
    high,low=sorted((luminance(front),luminance(back)),reverse=True)
    return (high+.05)/(low+.05)


class InjectProxy:
    def __init__(self,upstream_netloc,strip_fetch_metadata=False):
        host,_,port=upstream_netloc.partition(':')
        self.upstream=(host,int(port))
        # 不带 Sec-Fetch-* 的浏览器（部分桌面浏览器/代理会剥掉）由这个开关模拟。
        self.strip_fetch_metadata=strip_fetch_metadata
        self.identity=''.join(f'{name}: {value}\r\n' for name,value in HEADERS.items())
        self.faults=[]
        proxy=self
        class handler(http.server.BaseHTTPRequestHandler):
            protocol_version='HTTP/1.1'
            def log_message(self,*_):pass
            def serve(self):proxy.serve(self)
            do_GET=do_POST=do_PUT=do_DELETE=do_PATCH=do_HEAD=do_OPTIONS=serve
        class server(http.server.ThreadingHTTPServer):
            daemon_threads=True;request_queue_size=64
        self.server=server(('127.0.0.1',0),handler)
        threading.Thread(target=self.server.serve_forever,daemon=True).start()

    def __enter__(self):return self

    def __exit__(self,*_):self.close()

    def close(self):
        self.server.shutdown();self.server.server_close()

    def origin(self):return f'http://127.0.0.1:{self.server.server_address[1]}'

    def upstream_origin(self):return 'http://{}:{}'.format(*self.upstream)

    def serve(self,handler):
        handler.close_connection=True
        try:
            if (handler.headers.get('Upgrade') or '').lower()=='websocket':self.relay_upgrade(handler)
            else:self.forward_http(handler)
        except OSError as error:self.faults.append(sanitize(error))
        finally:
            try:handler.connection.close()
            except OSError:pass

    def forward_http(self,handler):
        length=int(handler.headers.get('Content-Length') or 0)
        body=handler.rfile.read(length) if length else None
        headers={name:value for name,value in handler.headers.items()
                 if name.lower() not in ('host','origin','content-length','connection','keep-alive','transfer-encoding')
                 and not (self.strip_fetch_metadata and name.lower().startswith('sec-fetch-'))}
        headers.update(HEADERS)
        headers.update({'Host':'{}:{}'.format(*self.upstream),'Origin':self.upstream_origin(),'Connection':'close'})
        conn=http.client.HTTPConnection(*self.upstream,timeout=30)
        conn.request(handler.command,handler.path,body=body,headers=headers)
        resp=conn.getresponse();data=resp.read();conn.close()
        head=[f'HTTP/1.1 {resp.status} {resp.reason}\r\n']
        head+=[f'{name}: {value}\r\n' for name,value in resp.getheaders()
               if name.lower() not in ('transfer-encoding','connection','keep-alive','content-length')]
        if resp.status not in (204,304):head.append(f'Content-Length: {len(data)}\r\n')
        head.append('Connection: close\r\n\r\n')
        handler.connection.sendall(''.join(head).encode()+data)

    def relay_upgrade(self,handler):
        head=''.join(f'{name}: {value}\r\n' for name,value in handler.headers.items()
                     if name.lower() not in ('host','origin','content-length','proxy-connection')
                     and not (self.strip_fetch_metadata and name.lower().startswith('sec-fetch-')))
        request=(f'{handler.command} {handler.path} HTTP/1.1\r\n'
                 f'Host: {self.upstream[0]}:{self.upstream[1]}\r\n'
                 f'Origin: {self.upstream_origin()}\r\n'+head+self.identity+'\r\n').encode()
        upstream=socket.create_connection(self.upstream,timeout=10)
        upstream.sendall(request)
        raw=b''
        while b'\r\n\r\n' not in raw:
            chunk=upstream.recv(65536)
            if not chunk:raise ConnectionError('supervisor closed before answering the upgrade')
            raw+=chunk
        answer,_,rest=raw.partition(b'\r\n\r\n')
        lines=answer.decode(errors='replace').split('\r\n')
        if lines[0].split()[1]!='101':raise ConnectionError('upgrade refused: '+lines[0])
        # The 10s handshake timeout races the daemon's 10s heartbeat after upgrade.
        upstream.settimeout(None)
        handler.connection.sendall(('\r\n'.join(lines)+'\r\n\r\n').encode())
        threading.Thread(target=self.pump,args=(upstream,handler.connection,rest),daemon=True).start()
        self.pump(handler.connection,upstream)

    @staticmethod
    def pump(src,dst,initial=b''):
        try:
            if initial:dst.sendall(initial)
            while True:
                data=src.recv(65536)
                if not data:break
                dst.sendall(data)
        except OSError:pass
        finally:
            for peer in (src,dst):
                try:peer.shutdown(socket.SHUT_RDWR)
                except OSError:pass
                try:peer.close()
                except OSError:pass


class ModelProvider:
    def __init__(self):
        self.paths=[]
        provider=self
        class handler(http.server.BaseHTTPRequestHandler):
            def log_message(self,*_):pass
            def do_GET(self):
                provider.paths.append(self.path)
                if self.path not in ('/v1/models','/v2/models'):
                    self.send_response(404);self.end_headers();return
                if self.headers.get('Authorization')!='Bearer fnos-synthetic-key':
                    self.send_response(401);self.end_headers();return
                body=json.dumps({'data':[{'id':'test-model','owned_by':'fnos-test'},{'id':'test-model'},{'id':'discovered-model'},{'slug':'third-model'}]}).encode()
                self.send_response(200);self.send_header('Content-Type','application/json');self.send_header('Content-Length',str(len(body)));self.end_headers();self.wfile.write(body)
        self.server=http.server.ThreadingHTTPServer(('127.0.0.1',0),handler)
        self.server.daemon_threads=True
        threading.Thread(target=self.server.serve_forever,daemon=True).start()

    @property
    def base(self):return f'http://127.0.0.1:{self.server.server_address[1]}'

    def close(self):
        self.server.shutdown();self.server.server_close()


def check_config_warnings(response):
    assert response['code'] == 0
    warnings = response['data'].get('warnings', [])
    # Do not echo the configuration or arbitrary diagnostic text into test logs.
    variables = [match[1] for item in warnings
                 if (match := re.search(r'Environment variable (KIMI_[A-Z0-9_]+)', item['message']))]
    assert not variables, f'Unexpected engine environment warnings: {variables}'
    return warnings


def search_available(request, api):
    paths = request(api.removesuffix('/api/v1') + '/openapi.json')['paths']
    assert isinstance(paths, dict) and '/api/v1/sessions' in paths
    return 'post' in paths.get('/api/v1/search', {})


def accept_test_project(page):
    # An already trusted workspace may dismiss its prompt during startup. Keep
    # the original node so a different dialog cannot inherit the acceptance.
    node = page.query_selector('.ui-dialog__overlay')
    if not node:
        return
    text = node.inner_text()
    assert 'Trust this project' in text or '信任此项目' in text, 'unexpected workbench dialog: ' + sanitize(text)[:120]
    button = node.query_selector('button.trust-opt.primary')
    assert button
    try:
        button.click(trial=True, timeout=5000)
    except Exception:
        if not node.evaluate('el => el.isConnected'):
            return
        raise
    with page.expect_response(lambda resp: '/api/v1/workspaces/' in resp.url and resp.url.endswith('/trust') and resp.request.method == 'POST', timeout=15000) as trust:
        button.click(timeout=10000)
    assert trust.value.status == 200, ('project trust', trust.value.status)
    page.wait_for_function('el => !el.isConnected', arg=node, timeout=15000)


NAS_MENU_ROW = '.add-menu:visible .fnos-nas-button, .msheet-add:visible .fnos-nas-button'
NAS_MENU_ENTRY = '.add-menu:visible .fnos-nas-entry, .msheet-add:visible .fnos-nas-entry'


def open_nas_menu(page):
    button = page.locator(NAS_MENU_ROW).first
    if not button.is_visible():
        page.locator('.composer-attach:visible').first.click()
        button.wait_for(state='visible', timeout=10000)
    return button


def close_nas_menu(page):
    page.keyboard.press('Escape')
    page.evaluate('''() => {
      for (const menu of document.querySelectorAll('.add-menu, .msheet-add')) {
        if (menu.getClientRects().length) menu.dispatchEvent(new KeyboardEvent('keydown', {key:'Escape', bubbles:true, cancelable:true}))
      }
    }''')
    page.wait_for_function('''() => [...document.querySelectorAll('.add-menu, .msheet-add')].every(menu => !menu.getClientRects().length)''', timeout=8000)


def hold_welcome(page,proxy,projects,seconds=HOLD_SECONDS):
    project=projects[0]
    sockets=[];api_failures=[];console_errors=[];file_responses=[]

    def track(ws):
        state={'url':ws.url.split('?',1)[0],'query':ws.url.split('?',1)[1] if '?' in ws.url else '','pings':0,'pongs':0,'others':0,'errors':0,'closed':False}
        sockets.append(state)
        opened=time.monotonic()
        def received(frame):
            if '"type":"ping"' in sanitize(frame):
                state['pings']+=1
                state.setdefault('ping_seconds',[]).append(round(time.monotonic()-opened,1))
            else:state['others']+=1
        def sent(frame):
            if '"type":"pong"' in sanitize(frame):state['pongs']+=1
        ws.on('framereceived',received);ws.on('framesent',sent)
        ws.on('socketerror',lambda _:state.__setitem__('errors',state['errors']+1))
        ws.on('close',lambda *_:state.__setitem__('closed',True))

    page.on('websocket',track)
    page.on('response',lambda resp:api_failures.append((resp.status,sanitize(resp.url)))
            if '/api/v1/' in resp.url and resp.status>=400 else None)
    page.on('response',lambda resp:file_responses.append(resp.status)
            if '/api/v1/files' in resp.url else None)
    page.on('console',lambda msg:console_errors.append(sanitize(msg.text))
            if msg.type=='error' and 'WebSocket' in msg.text else None)
    with page.expect_response(lambda resp:'/instance/' in resp.url and '/api/v1/meta' in resp.url and resp.status==200,timeout=15000):
        page.goto(proxy.origin()+'/app/kimicode/web/')
    assert page.evaluate('async () => { await WebAssembly.compile(Uint8Array.of(0,97,115,109,1,0,0,0)); return true; }'),'native syntax rendering requires WebAssembly under the workspace CSP'
    # DevTools permits eval by default, including synchronous scripts it invokes.
    # Explicitly disable that privilege when checking the document's actual CSP.
    cdp=page.context.new_cdp_session(page)
    try:
        evaluation=cdp.send('Runtime.evaluate',{'expression':'try { new Function("return 1"); "allowed"; } catch (error) { error instanceof EvalError ? "blocked" : "error"; }',
            'returnByValue':True,'allowUnsafeEvalBlockedByCSP':False})
        assert evaluation['result'].get('value')=='blocked','WebAssembly support must not enable JavaScript unsafe-eval'
    finally:cdp.detach()
    overlay=page.locator('.ui-dialog__overlay')
    # Another project can prompt immediately after the first one. The handler
    # waits for its own node and verifies each new dialog before interacting.
    page.add_locator_handler(overlay, lambda: accept_test_project(page), no_wait_after=True)
    skip=page.get_by_role('button',name=re.compile('^(Skip|跳过)$'))
    if skip.count() and skip.is_visible():
        skip.click()
    page.wait_for_function("() => !document.body.innerText.includes('No project')",timeout=15000)
    workspace=page.locator('.fnos-workspace')
    summary=workspace.locator('summary')
    summary.wait_for()
    assert summary.locator('span').inner_text()==str(len(projects))
    assert not workspace.locator('ul').is_visible(),'workspace paths must start collapsed'
    assert workspace.locator('code').all_text_contents()==[str(item) for item in projects]
    for item in projects:
        page.get_by_text(item.name,exact=True).first.wait_for(state='visible',timeout=15000)
    # NAS entry lives inside the native "+" menu right after the first row (文件), never in .toolbar-left.
    # 2.11.0 mounts the onboarding wizard after (or behind) the trust dialog; dismiss both until quiet.
    wizard_settle_deadline=time.monotonic()+20
    wizard_quiet_until=time.monotonic()+1.0
    while time.monotonic()<wizard_settle_deadline:
        node=page.query_selector('.ui-dialog__overlay')
        if node and node.is_visible():
            accept_test_project(page)
            wizard_quiet_until=time.monotonic()+1.0
            continue
        skip=page.get_by_role('button',name=re.compile('^(Skip|跳过)$'))
        if skip.count() and skip.first.is_visible():
            skip.first.click()
            wizard_quiet_until=time.monotonic()+1.0
            continue
        if time.monotonic()>=wizard_quiet_until:
            break
        page.wait_for_timeout(100)
    assert page.locator('.toolbar-left .fnos-nas-button').count()==0, 'NAS entry must not be injected into the composer toolbar'
    open_nas_menu(page)
    menu_row=page.locator(NAS_MENU_ENTRY).first
    assert menu_row.evaluate("el => el.parentElement.children[1] === el && !!el.previousElementSibling.querySelector('.am-name')"), 'NAS row must sit immediately after the first native menu entry'
    nas_button=menu_row.locator('button.am-row.fnos-nas-button')
    assert nas_button.is_visible(),'NAS menu row must be visible inside the native + menu'
    assert nas_button.locator('.am-icon svg[aria-hidden="true"]').count()==1, 'NAS menu row uses a decorative icon matching upstream'
    assert menu_row.locator('.am-name').inner_text()=='从飞牛选择'
    assert menu_row.locator('.am-desc').is_visible()
    assert menu_row.locator('.am-shortcut, kbd').count()==0
    first_row=page.locator('.add-menu:visible .am-entry:not(.fnos-nas-entry) .am-row, .msheet-add:visible .am-entry:not(.fnos-nas-entry) .am-row').first
    first_row.focus()
    page.keyboard.press('ArrowDown')
    assert page.evaluate("document.activeElement && document.activeElement.classList.contains('fnos-nas-button')"), 'native ArrowDown menu navigation must include the NAS row'
    page.mouse.move(0, 0)
    original_viewport=page.viewport_size
    if original_viewport and original_viewport['width']>720:
        for width in (320,390):
            page.set_viewport_size({'width':width,'height':844})
            page.wait_for_timeout(250)
            open_nas_menu(page)
            row=page.locator(NAS_MENU_ENTRY).first
            row.wait_for(state='visible')
            assert row.evaluate('el => { const b=el.getBoundingClientRect(), m=el.closest(".add-menu,.msheet-add,.sheet-panel").getBoundingClientRect(); return b.left>=0 && b.left>=m.left-1 && b.right<=m.right+1 && b.right<=innerWidth+1; }'), 'NAS menu row must fit within the narrow viewport menu'
            close_nas_menu(page)
        page.set_viewport_size(original_viewport)
        page.wait_for_timeout(250)
        open_nas_menu(page)
    page.evaluate('''() => {
      window.__fnosStableButton = document.querySelector('.fnos-nas-button')
      const unrelated = document.createElement('div')
      unrelated.id = 'fnos-unrelated-mutation'
      unrelated.textContent = 'observer probe'
      document.body.appendChild(unrelated)
    }''')
    page.wait_for_timeout(150)
    assert page.evaluate("document.querySelector('.fnos-nas-button') === window.__fnosStableButton && window.__fnosStableButton.isConnected"),'NAS menu row must preserve node identity across unrelated DOM updates'
    page.evaluate("document.getElementById('fnos-unrelated-mutation').remove()")
    close_nas_menu(page)
    assert page.locator('.add-menu .fnos-nas-button').count()==0, 'desktop NAS row must unmount together with the native menu'
    assert page.locator('input.file-input-hidden[type="file"]').count()==1,'native upload input must remain available'
    editor=page.locator('[contenteditable=true]').first
    # Trust prompts can mount after the composer or appear once per project.
    # Playwright stops consulting locator handlers once an action is already
    # retrying an inert target, so settle every prompt before filling.
    settle_deadline=time.monotonic()+15
    quiet_until=time.monotonic()+1.5
    while time.monotonic()<settle_deadline:
        node=page.query_selector('.ui-dialog__overlay')
        if node and node.is_visible():
            accept_test_project(page)
            quiet_until=time.monotonic()+1.5
            continue
        skip=page.get_by_role('button',name=re.compile('^(Skip|跳过)$'))
        if skip.count() and skip.first.is_visible():
            skip.first.click()
            quiet_until=time.monotonic()+1.5
            continue
        if time.monotonic()>=quiet_until and not editor.evaluate('el => !!el.closest("[inert]")'):
            break
        page.wait_for_timeout(100)
    editor.fill('workspace visibility probe')
    assert not page.get_by_text('Project host',exact=True).is_visible(),'editing must not open the new-project dialog'
    editor.fill('')
    deadline=time.monotonic()+seconds
    toasts=[]
    while time.monotonic()<deadline:
        time.sleep(2)
        found=page.evaluate(WELCOME_WARNING_JS)
        if found and not toasts:toasts=found
    assert not proxy.faults,proxy.faults
    assert len(sockets)==1,sockets
    socket=sockets[0]
    # 令牌走子协议，握手地址不带查询参数（避免进入访问日志）。
    assert not socket['query'],socket['url']
    assert not socket['closed'] and not socket['errors'],socket
    assert socket['pings']>=3 and socket['pongs']>=socket['pings'],socket
    assert re.search('/app/kimicode/web/instance/[0-9a-f-]+/api/v1/ws$',socket['url']),socket['url']
    assert not toasts,toasts
    assert not console_errors,console_errors
    assert not api_failures,api_failures
    page.locator('input.file-input-hidden[type="file"]').set_input_files(str(project/'native.txt'))
    page.locator('.attachment-pill[data-attachment-name="native.txt"]').wait_for(state='visible',timeout=15000)
    state='local-plugin-callback'
    page.evaluate('state => sessionStorage.setItem("kimicode.fnos-file-authorization",JSON.stringify({state,time:Date.now()}))',state)
    query=urlencode({'method':'pickUserFile','state':state,'status':'success','appName':'kimicode','path':json.dumps([str(project/'sentinel')])})
    def delay_session_boot(route):
        time.sleep(2);route.continue_()
    page.route('**/api/v1/sessions',delay_session_boot)
    with page.expect_response(lambda resp:'/api/v1/files' in resp.url and resp.status==200,timeout=40000) as callback_upload:
        page.goto(proxy.origin()+'/app/kimicode/web/?'+query)
    attachment=page.locator('.attachment-pill[data-attachment-name="sentinel"]')
    attachment.wait_for(state='visible',timeout=40000)
    assert page.locator('.fnos-notice').get_by_text('已将 sentinel 添加到当前消息。',exact=True).is_visible()
    page.wait_for_timeout(2500)
    assert attachment.is_visible(),'NAS attachment must survive initial session restoration'
    assert callback_upload.value.status==200
    assert file_responses.count(200)>=1,file_responses
    page.remove_locator_handler(overlay)
    if overlay.count():
        accept_test_project(page)
    skip=page.get_by_role('button',name=re.compile('^(Skip|跳过)$'))
    if skip.count() and skip.is_visible():
        skip.click()
        page.locator('.wizard').wait_for(state='detached',timeout=15000)
    # Interact after onboarding, on the same page as the restored attachment.
    summary.click()
    workspace.locator('ul').wait_for()
    assert workspace.locator('code').all_inner_texts()==[str(item) for item in projects]
    summary.press('Space')
    workspace.locator('ul').wait_for(state='hidden')
    assert attachment.is_visible()
    page.locator('.side-footer-settings').click()
    page.get_by_role('tab',name=re.compile('^(Lab|实验室)$')).click()
    progress=page.get_by_role('switch',name=re.compile('^(Progress updates|进展更新)$'))
    progress.wait_for(state='visible',timeout=15000)
    assert not progress.is_disabled(),'the native progress-update switch must be writable on Web'
    for checked in ('true','false'):
        with page.expect_response(lambda resp:'/api/v1/config' in resp.url and resp.request.method=='POST' and resp.status==200,timeout=15000) as pending:
            progress.click()
        payload=json.loads(pending.value.request.post_data or '{}')
        assert 'notify_user' in json.dumps(payload),payload
        page.wait_for_function('(args) => args.el.getAttribute("aria-checked") === args.checked',arg={'el':progress.element_handle(),'checked':checked})
    assert not api_failures,api_failures
    print('Native Lab progress-update switch saved on and off through the packaged Web UI without HTTP 403.',flush=True)
    assert not api_failures,api_failures
    print('Native picker and fnOS authorization callback both produced visible composer attachments with successful file uploads.',flush=True)
    print(f'Welcome page held {seconds}s through the loopback gateway: one persistent WebSocket, '
          f"{socket['pings']} pings at {socket['ping_seconds']}s answered with {socket['pongs']} pongs, no socket errors, closes, or warning toasts.",flush=True)

def workbench_file_panel(origin, project, workspace_id):
    # Native 2.11 Files panel on the welcome page (no active session) lists via
    # workspace/fs:list and previews via fs:content. Upstream sends
    # allow_external_symlinks=true, so this exercises the packaged bridge rewrite
    # end to end while direct API true remains rejected by the caller.
    with InjectProxy(urlsplit(origin).netloc) as proxy:
        with sync_playwright() as tool:
            browser = launch_browser(tool, args=['--no-sandbox', '--lang=zh-CN'])
            context = browser.new_context(viewport={'width': 1440, 'height': 900})
            context.add_init_script(f"localStorage.setItem('kimi-active-workspace', {json.dumps(workspace_id)});")
            page = context.new_page()
            fs_failures = []
            def watch_fs(resp):
                path = urlsplit(resp.url).path
                if (path.endswith('/api/v1/workspace/fs:list') or path.endswith('/api/v1/fs:content')
                        or re.search(r'/api/v1/sessions/[^/]+/fs:(list|read)$', path)) and resp.status >= 400:
                    fs_failures.append((path, resp.status))
            page.on('response', watch_fs)
            overlay = page.locator('.ui-dialog__overlay')
            page.add_locator_handler(overlay, lambda: accept_test_project(page), no_wait_after=True)
            try:
                with page.expect_response(lambda resp: '/instance/' in resp.url and '/api/v1/meta' in resp.url and resp.status == 200, timeout=15000):
                    page.goto(proxy.origin() + '/app/kimicode/web/')
                settle_test_dialogs(page)
                panel = page.locator('.files-panel')
                row = panel.locator('.file-tree .tree-row[data-file-kind="file"][data-file-path="native.txt"], .file-tree .tree-row[data-file-kind="file"][data-file-path$="/native.txt"]').first
                if not panel.is_visible():
                    with page.expect_response(lambda resp: urlsplit(resp.url).path.endswith('/api/v1/workspace/fs:list') and resp.request.method == 'POST', timeout=20000) as listed:
                        page.keyboard.press('Control+Shift+E')
                    response = listed.value
                    assert response.status == 200, ('workspace/fs:list must pass policy through bridge', response.status)
                    payload = json.loads(response.request.post_data or '{}')
                    assert payload.get('workspace') == workspace_id, 'file panel listed an unexpected workspace'
                    assert payload.get('allow_external_symlinks') is False, 'browser fs:list must send allow_external_symlinks:false'
                    data = response.json()
                    assert data['code'] == 0 and any(item.get('name') == 'native.txt' for item in data['data']['items']), data.get('code')
                panel.wait_for(state='visible', timeout=15000)
                row.wait_for(state='visible', timeout=20000)
                assert panel.locator('.tree-row.is-error').count() == 0
                with page.expect_response(lambda resp: urlsplit(resp.url).path.endswith('/api/v1/fs:content') and resp.request.method == 'GET', timeout=20000) as preview:
                    row.click()
                assert preview.value.status == 200, ('preview fs:content must return 200', preview.value.status)
                assert parse_qs(urlsplit(preview.value.url).query).get('path') == [str(project / 'native.txt')]
                fetched_preview = page.evaluate("(url) => fetch(url, {cache: 'no-store'}).then(async r => ({status: r.status, text: await r.text()}))", preview.value.url)
                assert fetched_preview['status'] == 200 and fetched_preview['text'] == 'native picker', repr(fetched_preview)
                preview_view = panel.locator('.file-preview').first
                preview_view.filter(has_text='native picker').wait_for(state='visible', timeout=15000)
                assert preview_view.locator('.fp-error').count() == 0
                SCREENSHOTS.mkdir(parents=True, exist_ok=True)
                page.screenshot(path=str(SCREENSHOTS / 'workbench-file-panel-preview.png'), full_page=True)
                assert not fs_failures, fs_failures
            finally:
                page.remove_locator_handler(overlay)
                browser.close()
    print('Native Files panel listed and previewed native.txt through the bridge without fs 403; wire allow_external_symlinks was false.', flush=True)





@contextmanager
def server(root, target, *, data_root=None):
    cmd = root/'cmd'
    data = data_root if data_root is not None else root
    env = dict(PATH='/usr/bin:/bin', HOME=str(root), TRIM_APPDEST=str(target),
               KIMICODE_DEV_TCP='127.0.0.1:0', KIMICODE_WEB_LISTEN='127.0.0.1:0', KIMICODE_DATA_DIR=str(data/'private'),
               KIMICODE_ENGINE_HELPER=str(cmd/'engine-store.py'),
               KIMICODE_SANDBOX=str(cmd/'kimi-code-sandbox'),KIMI_CODE_CACHE_DIR=str(data/'cache'))
    if (cmd/'kimi-code').exists():
        env.update(KIMI_CODE_BINARY=str(cmd/'kimi-code'),KIMICODE_EXECUTOR_BINARY=str(cmd/'kimi-code'))
    proc=subprocess.Popen([cmd/'kimicode-supervisor'],env=env,stderr=subprocess.PIPE)
    try:
        with selectors.DefaultSelector() as sel:
            sel.register(proc.stderr, selectors.EVENT_READ)
            if not sel.select(15): raise AssertionError('supervisor readiness timeout')
        line=proc.stderr.readline().decode(); match=re.search(r'development TCP at (127.0.0.1:\d+)',line)
        if not match:
            line+=f'\nsupervisor exit status: {proc.poll()}\n'
            line+=proc.stderr.read().decode() if proc.poll() is not None else ''
        assert match,line
        yield 'http://'+match[1]
    finally:
        proc.terminate();proc.wait(timeout=16)


def check_lan_workbench_entry(page, lan):
    panel = page.get_by_role('region', name='Kimi Web 内网访问')
    link = panel.get_by_role('link', name=re.compile('^打开内网工作台'))
    link.wait_for()
    url = lan + '/app/kimicode/web/'
    assert link.get_attribute('href') == url
    assert panel.locator('.action-address').inner_text() == url
    background, decoration = link.evaluate('el => { const style = getComputedStyle(el); return [style.backgroundColor, style.textDecorationLine] }')
    refresh = panel.get_by_role('button', name='刷新', exact=True)
    secondary = refresh.evaluate('el => getComputedStyle(el).backgroundColor')
    assert background == secondary and decoration == 'none', 'LAN entry must use the neutral secondary button surface'
    if page.evaluate('matchMedia("(pointer: coarse)").matches'):
        assert link.bounding_box()['height'] >= 44
    refresh.focus()
    page.keyboard.press('Tab')
    assert link.evaluate('el => el === document.activeElement && getComputedStyle(el).outlineStyle !== "none"')
    with page.expect_popup() as opened:
        page.keyboard.press('Enter')
    popup = opened.value
    try:
        popup.wait_for_url(url)
        assert popup.evaluate('window.opener === null')
    finally:
        popup.close()


def check_project_picker(origin, project, request):
    child = project / 'picker-child'
    fresh = project.with_name(project.name + '-new')
    for directory in (child, fresh):
        directory.mkdir(exist_ok=True)
    with sync_playwright() as tool, InjectProxy(urlsplit(origin).netloc) as proxy:
        browser = launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
        page = browser.new_page()
        page.set_default_timeout(10000)
        trust = page.get_by_role('dialog').filter(has_text=re.compile('Trust this project|信任此项目'))
        page.add_locator_handler(trust, lambda: accept_test_project(page))
        skip = page.get_by_role('button', name=re.compile('^(Skip|跳过)$'))
        page.add_locator_handler(skip, lambda: skip.click())
        page.goto(proxy.origin() + '/app/kimicode/web/')
        page.locator('.fnos-workspace summary').wait_for()
        instance = page.locator('meta[name="fnos-instance"]').get_attribute('content')
        endpoint = '/api/plugin/fnos/projects'
        before = request('/api/plugin/fnos/state')['paths']
        request(endpoint, {'instance': 'stale', 'paths': [str(fresh)]}, expected=409)
        request(endpoint, {'instance': instance, 'paths': [str(fresh), str(fresh / 'missing')]}, expected=400)
        request(endpoint, {'instance': instance, 'paths': [str(child)]}, expected=204)
        assert before == request('/api/plugin/fnos/state')['paths']
        def open_dialog():
            page.get_by_role('button', name=re.compile('^(New Project|新建项目)$')).first.click()
            page.locator('.fnos-project-picker option').nth(1).wait_for(state='attached')

        def picker(route):
            params = parse_qs(urlsplit(route.request.url).query)
            query = urlencode(dict(method='pickSharedFile', state=params['state'][0], appName='kimicode', **result))
            route.fulfill(content_type='text/html', body='<script>location.replace(' + json.dumps(params['redirectUri'][0] + '?' + query) + ')</script>')

        page.context.route('**/app-auth/pick-shared-file?*', picker)
        choose = page.get_by_role('button', name='从飞牛新增授权')
        submit = page.locator('.we-panel').get_by_role('button', name=re.compile('^(Create|创建)$'))
        status = page.locator('.fnos-dir-status')
        open_dialog()
        page.locator('.fnos-project-picker select').select_option(str(project))
        status.filter(has_text='控制面板已授权').wait_for()
        page.locator('.we-dir-rm').click()
        result = {'status': 'success', 'path': json.dumps([str(child)])}
        choose.click()
        status.filter(has_text='控制面板已授权').wait_for()
        submit.click()
        page.locator('.we-panel').wait_for(state='hidden')
        assert before == request('/api/plugin/fnos/state')['paths']
        assert request('/web/instance/' + instance + '/api/v1/meta')['code'] == 0
        open_dialog()
        name = page.locator('.we-panel input').first
        name.fill('Picker project')
        result = {'status': 'error', 'error': 'access_denied'}
        choose.click()
        page.get_by_text('飞牛未授予目录权限', exact=False).wait_for()
        assert name.input_value() == 'Picker project' and status.count() == 0
        result = {'status': 'success', 'path': json.dumps([str(fresh)])}
        choose.click()
        status.filter(has_text='新授权 · 待加入控制面板').wait_for()
        assert name.input_value() == 'Picker project'
        page.locator('.fnos-project-picker select').select_option(str(project))
        status.filter(has_text='控制面板已授权').wait_for()
        assert status.count() == 2
        page.set_viewport_size({'width': 375, 'height': 812})
        assert page.locator('.we-panel').evaluate('el => el.scrollWidth <= el.clientWidth + 1')
        page.set_viewport_size({'width': 1280, 'height': 720})
        confirmations = []
        def confirm_restart(dialog):
            confirmations.append(dialog.message)
            if len(confirmations) == 1:
                dialog.dismiss()
            else:
                dialog.accept()
        page.on('dialog', confirm_restart)
        responses = []
        page.on('response', lambda response: responses.append(response.status)
                if response.url.endswith('/api/plugin/fnos/projects') else None)
        with page.expect_event('dialog'):
            submit.click()
        assert str(fresh) in confirmations[0] and '重启' in confirmations[0]
        assert before == request('/api/plugin/fnos/state')['paths']
        with page.expect_response(lambda response: response.url.endswith('/api/plugin/fnos/projects') and response.request.method == 'POST', timeout=45000):
            submit.click()
        assert responses == [204], responses
        deadline = time.time() + 45
        items = []
        while time.time() < deadline:
            if request('/api/plugin/fnos/state')['paths'] == before + [str(fresh)]:
                items = request('/web/instance/' + instance + '/api/v1/workspaces')['data']['items']
                if any(item['root'] == str(fresh) for item in items):
                    break
            time.sleep(.1)
        current = page.locator('meta[name="fnos-instance"]').get_attribute('content')
        assert current == instance, (current, instance)
        assert request('/api/status')['service'] == 'running'
        plugin = request('/api/plugin/fnos/state')
        assert plugin['instance'] == instance and plugin['paths'] == before + [str(fresh)], plugin
        page.locator('.we-panel').wait_for(state='hidden', timeout=45000)
        page.get_by_text('Picker project', exact=True).first.wait_for()
        items = request('/web/instance/' + current + '/api/v1/workspaces')['data']['items']
        assert [(item['name'], item['additional_dirs']) for item in items if item['root'] == str(fresh)] == [('Picker project', [str(project)])]
        for item in items:
            if item['root'] == str(child):
                request('/web/instance/' + current + '/api/v1/workspaces/' + item['id'], method='DELETE')
        browser.close()
    request('/api/project', {'path': str(fresh)}, method='DELETE', expected=204)
    print('Project picker passed panel reuse, nested paths, refusal, restart confirmation and project recovery.', flush=True)


def check_workspace_renewal(root, target):
    # Simulate only the fnOS redirect. Use the packaged panel, real project API
    # and a replacement directory at the original path to exercise inode changes.
    data = root / 'renewal'
    project, other = data / '项目 A', data / 'other'
    for directory in (project, other, data / 'cache'):
        directory.mkdir(parents=True)
    with server(root, target, data_root=data) as origin, sync_playwright() as tool:
        browser = launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
        page = browser.new_page(extra_http_headers=HEADERS)
        panel = origin + '/app/kimicode/'
        api = panel + 'api/project'
        headers = {'Origin': origin}
        for path in (project, other):
            assert page.request.post(api, headers=headers, data={'path': str(path)}).status == 204
        project.rename(data / 'previous')
        project.mkdir()
        page.goto(panel + '#authorization')
        renew = page.get_by_role('button', name='重新授权 ' + str(project), exact=True)
        posts = []
        page.on('request', lambda req: posts.append(req.post_data_json)
                if req.url == api and req.method == 'POST' else None)

        def redirect(route):
            query = parse_qs(urlsplit(route.request.url).query)
            if 'path' in query:
                assert query['path'] == [str(project)]
            result = dict(method='authorizeSharedFile' if 'path' in query else 'pickSharedFile',
                          appName='kimicode', state=query['state'][0], status='success',
                          path=json.dumps(query.get('path', [str(data / 'previous')])))
            result.update(changes)
            callback = query['redirectUri'][0] + '?' + urlencode(result)
            route.fulfill(content_type='text/html', body='<script>location.replace(' + json.dumps(callback) + ')</script>')

        page.route('**/app-auth/authorize-shared-file?*', redirect)
        for changes, reason in [({'status': 'error', 'error': 'access_denied'}, '目录授权被拒绝'),
                                ({'state': 'mismatch'}, '无法校验'),
                                ({'path': json.dumps([str(other)])}, '与原工作区不一致')]:
            renew.click()
            page.locator('#path-error').filter(has_text=reason).wait_for(timeout=5000)
            assert posts == []
        changes = {}
        # ACLs on the NAS can keep a chmod 0555 directory writable even in tests.
        # Exercise the panel's handling of a failed write probe explicitly.
        def read_only(route):
            route.fulfill(status=403, json={'error': '项目目录不可写或已发生变化'})

        page.route(api, read_only)
        renew.click()
        page.get_by_role('alert').filter(has_text='项目目录不可写').wait_for(timeout=5000)
        assert not page.get_by_text('工作区已恢复读写权限', exact=False).is_visible()
        page.unroute(api, read_only)
        posts.clear()
        project.rmdir()
        renew.click()
        page.get_by_role('alert').filter(has_text='无法访问项目目录').wait_for(timeout=5000)
        assert posts == [{'path': str(project), 'renew_only': True}]
        posts.clear()
        project.mkdir()
        renew.click()
        page.get_by_text('工作区已恢复读写权限：' + str(project), exact=True).wait_for(timeout=5000)
        assert not renew.is_visible()
        page.reload()
        page.get_by_text('已授权工作区', exact=True).wait_for()
        assert posts == [{'path': str(project), 'renew_only': True}]
        status_after = page.request.get(panel + 'api/status').json()
        assert status_after['projects'] == [
            {'path': str(path), 'authorized': True, 'writable': True} for path in (project, other)]
        assert status_after['service'] == 'stopped', status_after
        page.route('**/app-auth/pick-shared-file?*', redirect)
        page.get_by_role('button', name='从飞牛选择目录').click()
        page.wait_for_function('path => document.querySelector("#project-path")?.value === path',
                               arg=str(data / 'previous'), timeout=5000)
        assert len(posts) == 1
        project.rename(data / 'replacement')
        project.symlink_to(other, target_is_directory=True)
        assert page.request.post(api, headers=headers, data=posts[0]).status == 409
        project.unlink()
        (data / 'replacement').rename(project)
        assert page.request.delete(api, headers=headers, data={'path': str(project)}).status == 204
        assert page.request.post(api, headers=headers, data=posts[0]).status == 409
        browser.close()


def check_plugin_reconnect(page, plugin):
    # Isolated page, deterministic outage. No service traffic or user data.
    page.evaluate('''() => {
        document.head.insertAdjacentHTML('beforeend', '<meta name="fnos-instance" content="abcd"><meta name="fnos-web" content="npm">')
        window.WebSocket = class extends EventTarget { close() {} }
    }''')
    page.add_script_tag(path=str(plugin))
    calls = []
    def archived(route):
        calls.append(route.request.method)
        route.fulfill(status=200 if len(calls) == 2 else 503, body='{}')
    page.route('**/instance/abcd/api/v1/sessions?*', archived)
    result = page.evaluate('''async () => {
        const prefix = '/app/kimicode/web/instance/abcd/api/v1/'
        const list = prefix + 'sessions?archived=true&page_size=50&include=git'
        const read = async (url, options) => (await fetch(url, options)).status
        const results = [await read(list), await read(list), await read(list, {method:'POST'}),
          await read(prefix+'sessions?archived=false')]
        const controller = new AbortController()
        const pending = read(list, {signal:controller.signal}).catch(error => error.name)
        setTimeout(() => controller.abort(), 100)
        results.push(await pending)
        return results
    }''')
    assert result == [200, 503, 503, 503, 'AbortError'], result
    assert calls == ['GET','GET','GET','GET','POST','GET','GET'], calls
    page.evaluate('''() => {
        window.genericErrors = 0
        window.disconnect = () => {
            const socket = new WebSocket('/app/kimicode/web/instance/abcd/api/v1/ws')
            socket.addEventListener('error', () => window.genericErrors++)
            socket.dispatchEvent(new Event('error'))
            socket.dispatchEvent(new Event('close'))
        }
        disconnect(); disconnect(); disconnect()
    }''')
    notice = page.locator('.fnos-notice[data-connection="offline"]')
    notice.wait_for(timeout=4000)
    page.evaluate('disconnect()')
    assert notice.count() == 1 and page.evaluate('window.genericErrors') == 0
    page.evaluate("new WebSocket('/app/kimicode/web/instance/abcd/api/v1/ws').dispatchEvent(new Event('open'))")
    assert not notice.count()
    print('Archived list retries once on 503, stops on abort, never replays writes. One offline notice clears on reconnect.', flush=True)


def settle_test_dialogs(page, seconds=20):
    deadline = time.monotonic() + seconds
    quiet_until = time.monotonic() + 0.8
    while time.monotonic() < deadline:
        node = page.query_selector('.ui-dialog__overlay')
        if node and node.is_visible():
            accept_test_project(page)
            quiet_until = time.monotonic() + 0.8
            continue
        skip = page.get_by_role('button', name=re.compile('^(Skip|跳过)$'))
        if skip.count() and skip.first.is_visible():
            try:
                skip.first.click(timeout=3000)
            except Exception:
                pass
            quiet_until = time.monotonic() + 0.8
            continue
        if time.monotonic() >= quiet_until:
            break
        page.wait_for_timeout(100)


def check_plugin_entry(page, mobile):
    settle_test_dialogs(page)
    if mobile:
        page.wait_for_function("() => !!document.querySelector('.ms-avatar-btn, .ms-rail-avatar, .topbar > button:last-child, .side-footer-settings')", timeout=15000)
        if page.locator('.ms-avatar-btn, .ms-rail-avatar').count():
            # 2.11.0 MobileAppShell mounts MobileTopBar nowhere; settings is MobileSettingsSheet
            # triggered by the (v-show mounted) avatar button, keeping the current session URL intact.
            page.evaluate("() => (document.querySelector('.ms-avatar-btn') || document.querySelector('.ms-rail-avatar')).click()")
            sheet = page.locator('.sheet-root:visible').filter(has=page.locator('.pref-home')).first
            sheet.locator('.pref-home').wait_for(state='visible', timeout=10000)
            body = sheet.locator('.sheet-body')
            assert not body.locator('[class*="fnos-"]').count(), 'fnOS must not add controls to mobile settings'
            assert not body.get_by_text('飞牛适配增强', exact=True).count()
            sheet.locator('.pref-close').click()
            sheet.wait_for(state='hidden', timeout=8000)
            return
        if not page.locator('.topbar > button:last-child:visible').count():
            page.locator('.side-footer-settings:visible').first.click()
            dialog = page.locator('[role="dialog"]:visible').last
            dialog.wait_for(state='visible', timeout=10000)
            page.keyboard.press('Escape')
            dialog.wait_for(state='hidden', timeout=8000)
            return
        page.locator('.topbar > button:last-child').click()
        sheet = page.locator('.sheet-body')
        sheet.locator('.srow.pref').first.wait_for()
        assert not sheet.locator('[class*="fnos-"]').count(), 'fnOS must not add controls to mobile settings'
        assert not sheet.get_by_text('飞牛适配增强', exact=True).count()
        page.keyboard.press('Escape')
        sheet.wait_for(state='hidden')
        return

    page.locator('.side-footer-settings').click()
    page.get_by_role('tab', name=re.compile('^(Plugins|插件)$')).click()
    panel = page.locator('.plugins-panel')
    panel.locator('.pp-toolbar').wait_for()
    card = panel.locator('.fnos-plugin-card')
    assert not card.count()
    installed = panel.get_by_role('tab', name=re.compile('^(My plugins|我的插件)$', re.I))
    installed.click()
    card.get_by_text('飞牛适配增强', exact=True).wait_for()
    card.get_by_text(PLUGIN_VERSION, exact=True).wait_for()
    setting = card.get_by_role('combobox')
    assert setting.input_value() == 'collapsed'
    setting.select_option('hidden')
    assert page.locator('.fnos-workspace').is_hidden() and not page.locator('.fnos-nas-button').is_visible()
    panel.get_by_role('tab', name=re.compile('^(Marketplace|Plugin marketplace|插件市场)$', re.I)).click()
    card.wait_for(state='detached')
    installed.click()
    assert setting.input_value() == 'hidden'
    setting.select_option('collapsed')
    page.locator('.fnos-workspace summary').wait_for()
    page.keyboard.press('Escape')
    panel.wait_for(state='hidden')
    assert page.locator('.toolbar-left .fnos-nas-button').count()==0
    open_nas_menu(page)
    row = page.locator(NAS_MENU_ENTRY).first
    assert row.locator('.am-name').inner_text() == '从飞牛选择'
    close_nas_menu(page)


def check_mobile_resume(origin, project, sid, api, restart):
    """Keep a phone tab open while the desktop changes a file and restarts Kimi."""
    with InjectProxy(urlsplit(origin).netloc) as proxy, sync_playwright() as tool:
        browser = launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
        desktop = browser.new_page()
        desktop.set_default_timeout(12000)
        desktop_trust = desktop.get_by_role('dialog').filter(has_text=re.compile('Trust this project|信任此项目'))
        desktop.add_locator_handler(desktop_trust, lambda: accept_test_project(desktop))
        phone = browser.new_page(viewport={'width': 390, 'height': 844}, is_mobile=True, has_touch=True,
                                 user_agent='Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36')
        url = proxy.origin() + '/app/kimicode/web/sessions/' + sid
        marker = project / 'resume-test.txt'
        marker.write_text('original')
        draft = '手机未发送的草稿'
        phone.set_default_timeout(12000)
        trust = phone.get_by_role('dialog').filter(has_text=re.compile('Trust this project|信任此项目'))
        phone.add_locator_handler(trust, lambda: accept_test_project(phone))
        skip = phone.get_by_role('button', name=re.compile('^(Skip|跳过)$'))
        phone.add_locator_handler(skip, lambda: skip.click())
        editor = phone.locator('[contenteditable=true]').first
        def snapshot(page, endpoint, content):
            assert page.url == url, page.url
            tag = page.locator('meta[name="fnos-instance"]').get_attribute('content')
            assert endpoint == f'/web/instance/{tag}/api/v1'
            reply = page.evaluate('''async path => {
                const read = async suffix => (await fetch(path + suffix, {cache: 'no-store'}))
                const {data} = await (await read('')).json()
                const state = await (await fetch('/app/kimicode/api/plugin/fnos/state')).json()
                return [data.id, data.environment_id, data.environment_cwd, state.paths,
                        await (await read('/fs/resume-test.txt:download')).text()]
            }''', '/app/kimicode' + endpoint + '/sessions/' + sid)
            assert reply[:3] == [sid, 'fnos', str(project)] and str(project) in reply[3] and reply[4] == content, reply
        try:
            for page in (desktop, phone):
                with page.expect_response(lambda r: r.url.endswith(api + '/sessions/' + sid) and r.ok):
                    page.goto(url)
                page.locator('[contenteditable=true]').first.wait_for()
                snapshot(page, api, 'original')
            check_plugin_entry(desktop, False)
            check_plugin_entry(phone, True)
            marker.write_text('desktop change')
            snapshot(desktop, api, 'desktop change')
            snapshot(phone, api, 'desktop change')
            editor.click()
            phone.keyboard.insert_text(draft)
            phone.get_by_text(draft, exact=True).first.wait_for()
            phone.evaluate("window.dispatchEvent(new Event('online'))")
            action = phone.get_by_role('button', name='重新打开当前会话', exact=True)
            assert not action.count()
            new_api = restart()
            assert new_api != api
            stale = '/app/kimicode' + api + '/sessions/' + sid
            writes = []
            phone.on('request', lambda r: writes.append(r.url) if r.method == 'POST' and r.url.endswith('/sessions') else None)
            assert phone.evaluate('async url => (await fetch(url)).status', stale) == 409
            assert phone.evaluate("async url => (await fetch(url, {method:'POST',body:'{}'})).status",
                                  '/app/kimicode' + api + '/sessions') == 409
            print('Both tabs read the same session and updated file. Old instance returned 409.', flush=True)
            phone.evaluate('''() => {
                document.dispatchEvent(new Event('visibilitychange'))
                window.dispatchEvent(new PageTransitionEvent('pageshow', {persisted: true}))
                window.dispatchEvent(new Event('online'))
            }''')
            action.wait_for(timeout=6000)
            assert action.count() == 1 and draft in editor.inner_text()
            assert not phone.evaluate(WELCOME_WARNING_JS), 'stale instance must have only the recovery notice'
            assert phone.locator('.fnos-nas-button,.fnos-workspace').count() == 0
            assert phone.evaluate('document.documentElement.scrollWidth <= innerWidth + 1')
            SCREENSHOTS.mkdir(parents=True, exist_ok=True)
            phone.screenshot(path=str(SCREENSHOTS / 'mobile-session-resume.png'))
            with phone.expect_response(lambda r: r.url.endswith(new_api + '/sessions/' + sid) and r.ok):
                action.click()
            phone.get_by_text(draft, exact=True).first.wait_for()
            snapshot(phone, new_api, 'desktop change')
            assert draft in editor.inner_text() and not action.count()
            assert writes == [proxy.origin() + '/app/kimicode' + api + '/sessions'], writes
            print('Mobile session, file and unsent draft restored without replaying stale requests.', flush=True)
            return new_api
        finally:
            browser.close()
            marker.unlink(missing_ok=True)


def test_project(root):
    project=root/'project';project.mkdir();(project/'sentinel').write_text('untouched');(project/'native.txt').write_text('native picker')
    subprocess.run(['git','init','-b','main',str(project)],check=True,capture_output=True)
    subprocess.run(['git','-C',str(project),'config','user.name','Candidate'],check=True)
    subprocess.run(['git','-C',str(project),'config','user.email','candidate@example.test'],check=True)
    subprocess.run(['git','-C',str(project),'add','sentinel','native.txt'],check=True)
    subprocess.run(['git','-C',str(project),'commit','-m','initial'],check=True,capture_output=True)
    return project


# The single main scenario: from the empty panel, the official stable entry is
# discovered through the helper catalog, downloaded from the official precise
# manifest and verified locally (digest, checksum, real --version), then
# selected, authorized on a temporary project and opened in the real Web.
# There is no offline package path.
def official_flow(root, target, probe=False, a2a_url=None, a2a_prompt_key=False, download_source='npmjs'):
    project=test_project(root)
    second=root/'project-two';second.mkdir();(second/'sentinel-two').write_text('second workspace')
    projects=[project,second]
    (root/'outside.txt').write_text('outside')
    cache=root/'cache';cache.mkdir()
    scratch=root/'app-temp';scratch.mkdir(mode=0o700);scratch.chmod(0o700)
    sandbox=subprocess.run([str(root/'cmd/kimi-code-sandbox'),'--tmp-root',scratch,'--project',str(project),'--project',str(second),'--','/bin/sh','-c',
        'test "$(cat "$1")" = untouched && test "$(cat "$2")" = "second workspace" && ! test -e "$3" && ! test -e "/proc/1/root$3" && ! test -e "/proc/self/root$3"','probe',str(project/'sentinel'),str(second/'sentinel-two'),str(root/'outside.txt')],
        env={'PATH':'/usr/bin:/bin','KIMI_CODE_CACHE_DIR':str(cache)},capture_output=True,text=True,timeout=20)
    assert sandbox.returncode==0,sandbox.stderr[:500]
    private=root/'private';probed=set()
    with server(root,target) as origin:
        def request(path, body=None, *, expected=200, raw=False, timeout=80, method=None, content_type=None, extra_headers=None, with_headers=False):
            headers={**HEADERS,'Origin':origin,**(extra_headers or {})}; conn=http.client.HTTPConnection(urlsplit(origin).netloc, timeout=timeout)
            if content_type: headers['Content-Type']=content_type
            if isinstance(body,Path):
                headers['Content-Length']=str(body.stat().st_size)
                with body.open('rb') as file: conn.request(method or 'POST','/app/kimicode'+path,file,headers)
            else:
                data=body if isinstance(body,bytes) else None if body is None else json.dumps(body).encode()
                if data is not None and not content_type: headers['Content-Type']='application/json'
                conn.request(method or ('GET' if data is None else 'POST'),'/app/kimicode'+path,data,headers)
            resp=conn.getresponse();data=resp.read();response_headers=dict(resp.getheaders());conn.close()
            assert resp.status==expected,(path,resp.status,sanitize(data.decode(errors='replace')))
            result=data if raw else json.loads(data) if data else None
            return (result,response_headers) if with_headers else result

        def boot(expected_version):
            request('/api/service/start',{},expected=202)
            deadline=time.monotonic()+15
            while time.monotonic()<deadline:
                state=request('/api/status')
                if state['service']=='running':break
                assert state['service']!='error',state['error'];time.sleep(.1)
            assert state['service']=='running',state
            html=request('/web/',raw=True).decode();tag=re.search('name="fnos-instance" content="([a-f0-9-]+)"',html)[1]
            api='/web/instance/'+tag+'/api/v1'
            assert request(api+'/meta')['data']['server_version']==expected_version
            check_config_warnings(request(api+'/config'))
            return api

        def start(expected_version, hold=True, *, started_api=None):
            api = started_api or boot(expected_version)
            boundary(api)
            plugin=request('/api/plugin/fnos/state')
            assert plugin['instance'] == api.split('/')[3]
            assert plugin['authorized'] is True and plugin['paths']==[str(item) for item in projects],plugin
            assert request('/api/plugin/fnos/file',{'path':str(project/'sentinel')},raw=True)==b'untouched'
            assert request('/api/plugin/fnos/file',{'path':str(second/'sentinel-two')},raw=True)==b'second workspace'
            request('/api/plugin/fnos/file',{'path':str(project.parent/'outside.txt')},expected=403)
            # Even inside an authorized root, symlink escapes and hidden paths never resolve.
            link_escape=project/'outside-link'
            link_escape.symlink_to(project.parent, target_is_directory=True)
            try:
                request('/api/plugin/fnos/file',{'path':str(link_escape/'outside.txt')},expected=404)
            finally:
                link_escape.unlink()
            (project/'.hidden-probe').write_text('hidden')
            try:
                request('/api/plugin/fnos/file',{'path':str(project/'.hidden-probe')},expected=400)
            finally:
                (project/'.hidden-probe').unlink()
            oversized=project/'oversized-probe.bin'
            with open(oversized,'wb') as handle:
                handle.truncate(16*1024*1024+1)
            try:
                reply=request('/api/plugin/fnos/file',{'path':str(oversized)},expected=413)
                assert reply['error']=='NAS 文件超过 16 MiB 大小上限',reply
            finally:
                oversized.unlink()
            multipart_boundary='----kimicode-fnOS-file-test'
            multipart=(f'--{multipart_boundary}\r\nContent-Disposition: form-data; name="file"; filename="sentinel.txt"\r\n'
                       'Content-Type: text/plain\r\n\r\n').encode()+b'native attachment\r\n'+f'\r\n--{multipart_boundary}--\r\n'.encode()
            upload=request(api+'/files',multipart,content_type=f'multipart/form-data; boundary={multipart_boundary}')
            uploaded=upload['data'];assert uploaded['name']=='sentinel.txt' and uploaded['size']==len(b'native attachment\r\n'),upload
            assert request(api+'/files/'+uploaded['id'],raw=True)==b'native attachment\r\n'
            assert request(api+'/files/'+uploaded['id'],method='DELETE')['data']['deleted'] is True
            request(api+'/files/'+uploaded['id'],expected=404)
            request(api+'/files',method='PUT',expected=403)
            request(api+'/files/'+uploaded['id'],{},method='POST',expected=403)
            if probe and expected_version not in probed:
                probed.add(expected_version)
                oauth_flow(api)
            with closing(websocket.create_connection(origin.replace('http:', 'ws:')+'/app/kimicode'+api+'/ws',header=HEADERS,origin=origin,timeout=5)) as ws:
                assert ws.getstatus()==101
            # A malformed bearer offer is not echoed or relayed. Valid offers are
            # covered by the browser and Rust regressions; the engine token stays
            # server-side regardless of the client-provided credential.
            conn=http.client.HTTPConnection(urlsplit(origin).netloc,timeout=5)
            conn.request('GET','/app/kimicode'+api+'/ws',headers={**HEADERS,'Origin':origin,
                'Upgrade':'websocket','Connection':'Upgrade',
                'Sec-WebSocket-Key':'dGhlIHNhbXBsZSBub25jZQ==','Sec-WebSocket-Version':'13',
                'Sec-WebSocket-Protocol':'kimi-code.bearer.probe-invalid'})
            resp=conn.getresponse()
            echo=resp.getheader('sec-websocket-protocol')
            assert resp.status==101 and echo is None and resp.getheader('sec-websocket-accept'),(resp.status,echo)
            conn.close()
            # 写操作令牌走子协议：跨站来源 + 有效令牌必须握手成功并回显该子协议；
            # 令牌放查询参数一律拒绝（握手地址不允许带查询串）。
            csrf_token=request('/api/csrf')['token']
            offered=f'kimi-csrf.{csrf_token}'
            conn=http.client.HTTPConnection(urlsplit(origin).netloc,timeout=5)
            conn.request('GET','/app/kimicode'+api+'/ws',headers={**HEADERS,'Origin':'https://attacker.example.test',
                'Upgrade':'websocket','Connection':'Upgrade',
                'Sec-WebSocket-Key':'dGhlIHNhbXBsZSBub25jZQ==','Sec-WebSocket-Version':'13',
                'Sec-WebSocket-Protocol':offered})
            resp=conn.getresponse();resp.read()
            assert resp.status==101 and resp.getheader('sec-websocket-protocol')==offered,(resp.status,resp.getheader('sec-websocket-protocol'))
            conn.close()
            conn=http.client.HTTPConnection(urlsplit(origin).netloc,timeout=5)
            conn.request('GET','/app/kimicode'+api+'/ws?kimi-csrf='+csrf_token,headers={**HEADERS,'Origin':origin,
                'Upgrade':'websocket','Connection':'Upgrade',
                'Sec-WebSocket-Key':'dGhlIHNhbXBsZSBub25jZQ==','Sec-WebSocket-Version':'13'})
            resp=conn.getresponse();resp.read()
            assert resp.status!=101,resp.status
            conn.close()
            # The workbench hold runs behind the loopback identity-injecting
            # proxy: real Chromium, real welcome page, real heartbeat frames.
            if not a2a_prompt_key and hold:
                with InjectProxy(urlsplit(origin).netloc) as proxy:
                    with sync_playwright() as tool:
                        browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                        hold_welcome(browser.new_page(),proxy,projects)
                        browser.close()
                # 不带 Sec-Fetch-* 的浏览器：写操作只能靠令牌放行，实时连接同理。
                token=request('/api/csrf')['token']
                settings=request('/api/web-access')
                body=json.dumps({'enabled':settings['enabled'],'port':settings['port'] or 5494,'auth_enabled':False}).encode()
                def csrf_probe(extra):
                    conn=http.client.HTTPConnection(urlsplit(origin).netloc,timeout=30)
                    conn.request('POST','/app/kimicode/api/web-access',body,
                                 {**HEADERS,'Content-Type':'application/json','Origin':'https://attacker.example.test',**extra})
                    response=conn.getresponse();response.read();conn.close();return response.status
                assert csrf_probe({})==403,csrf_probe({})
                # 带令牌时必须通过来源校验；业务状态可能返回 409，但不能再是 403。
                assert csrf_probe({'X-Kimicode-CSRF':token})!=403,csrf_probe({'X-Kimicode-CSRF':token})
                # 没有进行中的下载时，取消应返回 409（不会产生清理动作）。
                request('/api/engines/cancel',{'id':expected_version},expected=409)
                # 实时日志流：失败原因应通过 SSE 推送，而不是只能手动刷新。
                conn=http.client.HTTPConnection(urlsplit(origin).netloc,timeout=10)
                conn.request('GET','/app/kimicode/api/logs/stream',headers={**HEADERS,'Origin':origin})
                stream=conn.getresponse()
                assert stream.status==200 and stream.getheader('content-type').startswith('text/event-stream'),stream.status
                request('/api/engines/cancel',{'id':expected_version},expected=409)
                found=False
                for _ in range(20):
                    frame=stream.fp.readline().decode(errors='replace')
                    if not frame:break
                    if '管理操作失败' in frame:
                        found=True;break
                assert found,'SSE must stream management failure reasons'
                conn.close()
                with InjectProxy(urlsplit(origin).netloc,strip_fetch_metadata=True) as proxy:
                    with sync_playwright() as tool:
                        browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                        hold_welcome(browser.new_page(),proxy,projects)
                        browser.close()
                workspace_list={'workspace':str(project),'path':'.','allow_external_symlinks':False}
                allowed=request(api+'/workspace/fs:list',workspace_list)
                assert allowed['code']==0 and any(item['name']=='native.txt' for item in allowed['data']['items']),allowed
                request(api+'/workspace/fs:list',{**workspace_list,'allow_external_symlinks':True},expected=403)
                workspaces=request(api+'/workspaces')['data']['items']
                workspace_id=next(item['id'] for item in workspaces if item['root']==str(project))
                workbench_file_panel(origin,project,workspace_id)
                print('Writes and the live connection passed without Sec-Fetch metadata, using the CSRF token.',flush=True)
            return api

        def web_access_roundtrip(api, version):
            settings=request('/api/web-access')
            assert settings['enabled'] is False and settings['listening_port'] is None
            assert settings['auth_enabled'] is False and settings['password_configured'] is False
            request('/api/service/stop',{},expected=204)
            with sync_playwright() as tool:
                browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':390,'height':844})
                page.goto(origin+'/app/kimicode/#overview')
                page.locator('#web-access-listen').wait_for()
                # 引导已完成后，停用服务不应再次显示初始化引导。
                assert page.locator('.setup-guide').count()==0,'setup guide must stay hidden after completion'
                app_version=re.search(r'(?m)^version\s*=\s*(\S+)',(root/'manifest').read_text())[1]
                version_row=page.locator('.info-row').filter(has=page.get_by_text('应用版本',exact=True))
                assert version_row.locator('.info-val').inner_text()==app_version
                assert '引擎' not in page.locator('body').inner_text()
                assert not page.locator('#web-access-listen').is_checked()
                assert page.locator('#web-access-port').is_disabled()
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                page.screenshot(path=str(shots/'web-access-default-off-mobile.png'),full_page=True)
                page.locator('#web-access-listen').check()
                page.get_by_role('button',name='保存访问设置',exact=True).click()
                page.get_by_text('已开启免密内网访问，能连接此入口的人都可使用已授权工作区。',exact=True).wait_for()
                browser.close()
            api=start(version,hold=False)
            settings=request('/api/web-access')
            assert settings['enabled'] is True and settings['auth_enabled'] is False
            lan=f"http://127.0.0.1:{settings['listening_port']}"
            def direct(path, body=None, *, expected=200, cookie=None, method=None, headers=None, content_type='application/x-www-form-urlencoded'):
                head={'Origin':lan,**(headers or {})}
                if cookie:head['Cookie']=cookie
                if body is not None:head['Content-Type']=content_type
                conn=http.client.HTTPConnection(urlsplit(lan).netloc,timeout=15)
                conn.request(method or ('POST' if body is not None else 'GET'),path,body,head)
                response=conn.getresponse();data=response.read();result_headers=dict(response.getheaders());conn.close()
                assert response.status==expected,(path,response.status,sanitize(data.decode(errors='replace')))
                return data,result_headers
            def log_in(password, expected=303):
                html,_=direct('/app/kimicode/web/_login')
                csrf=re.search(rb'name="csrf" value="([a-f0-9]+)"',html)[1].decode()
                return direct('/app/kimicode/web/_login',urlencode({'csrf':csrf,'password':password,'next':'/app/kimicode/web/'}),expected=expected)
            def assert_unauthorized_ws(path,cookie=None):
                try:
                    ws=websocket.create_connection(lan.replace('http:','ws:')+'/app/kimicode'+path+'/ws',
                        origin=lan,cookie=cookie,header=HEADERS,timeout=5)
                except websocket.WebSocketBadStatusException as error:
                    assert error.status_code==401,error.status_code
                else:
                    ws.close();raise AssertionError('LAN websocket accepted unauthenticated access')
            html,_=direct('/app/kimicode/web/')
            assert b'fnos-instance' in html and b'name="fnos-entry" content="lan"' in html
            assert b'/app/kimicode/web/_plugins/fnos/client.js' in html
            assert b'projects.js' not in html and b'name="kimi-csrf"' not in html
            lan_client='/app/kimicode/web/_plugins/fnos/client.js'
            body,_=direct(lan_client)
            assert b'__kimiFnosPlugin' in body
            for path in ('/app/kimicode/','/app/kimicode/api/status','/app/kimicode/api/csrf',
                         '/app/kimicode/api/plugin/fnos/state','/app/kimicode/api/web-access','/app/kimicode/api/project',
                         '/app/kimicode/plugins/fnos/client.js'):
                direct(path,expected=404,headers=HEADERS)
            direct('/app/kimicode'+api+'/meta')
            boundary='fnos-lan-large-upload';payload=b'x'*(34*1024*1024)
            multipart=(f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="large.bin"\r\nContent-Type: application/octet-stream\r\n\r\n'.encode()
                       +payload+f'\r\n--{boundary}--\r\n'.encode())
            uploaded,_=direct('/app/kimicode'+api+'/files',multipart,content_type=f'multipart/form-data; boundary={boundary}')
            file_id=json.loads(uploaded)['data']['id']
            downloaded,_=direct('/app/kimicode'+api+'/files/'+file_id)
            assert downloaded==payload
            direct('/app/kimicode'+api+'/files/'+file_id,method='DELETE')
            with closing(websocket.create_connection(lan.replace('http:','ws:')+'/app/kimicode'+api+'/ws',origin=lan,timeout=5)) as ws:
                assert ws.getstatus()==101
            request('/api/web-access',{'enabled':True,'port':5494,'auth_enabled':True,'password':'fnos-web-test-pass'},expected=409)
            request('/api/service/stop',{},expected=204)
            with sync_playwright() as tool:
                browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                admin=browser.new_context(extra_http_headers=HEADERS,viewport={'width':390,'height':844})
                page=admin.new_page();page.goto(origin+'/app/kimicode/#overview')
                page.locator('#web-access-enabled').wait_for()
                check_lan_workbench_entry(page, lan)
                page.locator('#web-access-enabled').check()
                page.locator('#web-access-password').fill('fnos-web-test-pass')
                page.get_by_role('button',name='保存访问设置',exact=True).click()
                page.get_by_text('已启用内网工作台鉴权，旧登录会话已失效。',exact=True).wait_for()
                assert page.locator('#web-access-password').input_value()==''
                assert page.get_by_text('公网访问建议启用鉴权',exact=False).is_visible()
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                page.screenshot(path=str(shots/'web-access-mobile.png'),full_page=True)
                browser.close()
            api=start(version,hold=False)
            current=request('/api/web-access')
            assert current['auth_enabled'] is True and current['password_configured'] is True
            assert 'fnos-web-test-pass' not in json.dumps(current)
            direct('/app/kimicode'+api+'/meta',expected=401,headers=HEADERS)
            assert_unauthorized_ws(api)
            log_in('wrong-web-pass',expected=401)
            with sync_playwright() as tool:
                browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                visitor=browser.new_context(viewport={'width':390,'height':844})
                workbench=visitor.new_page();sockets=[];failures=[];mgmt_calls=[]
                def track(ws):
                    item={'closed':False,'received':0};sockets.append(item)
                    ws.on('close',lambda: item.update(closed=True))
                    ws.on('framereceived',lambda _: item.update(received=item['received']+1))
                    ws.on('socketerror',lambda _: failures.append('socket error'))
                workbench.on('websocket',track)
                workbench.on('response',lambda response: failures.append((urlsplit(response.url).path,response.status)) if response.status>=400 else None)
                workbench.on('pageerror',lambda error: failures.append(sanitize(str(error))))
                workbench.on('request',lambda r: mgmt_calls.append(r.url) if '/app/kimicode/api/' in r.url or '/app-auth/' in r.url else None)
                workbench.goto(lan+'/app/kimicode/web/')
                workbench.get_by_role('heading',name='登录 Kimi Web').wait_for()
                assert workbench.evaluate('document.documentElement.scrollWidth <= innerWidth')
                workbench.locator('#password').fill('fnos-web-test-pass')
                with workbench.expect_response(lambda response:'/api/v1/meta' in response.url and response.status==200,timeout=15000):
                    with workbench.expect_response(lambda response:urlsplit(response.url).path=='/app/kimicode/web/_login' and response.request.method=='POST') as submitted:
                        workbench.get_by_role('button',name='登录工作台',exact=True).click()
                    assert submitted.value.status==303,{'status':submitted.value.status,'body':sanitize(submitted.value.text()),'origin':submitted.value.request.headers.get('origin'),'fetch_site':submitted.value.request.headers.get('sec-fetch-site')}
                skip=workbench.get_by_role('button',name=re.compile('^(Skip|跳过)$'))
                if skip.count() and skip.is_visible():skip.click()
                deadline=time.monotonic()+20
                while time.monotonic()<deadline and not sockets:workbench.wait_for_timeout(200)
                assert len(sockets)==1,{'sockets':sockets,'page':urlsplit(workbench.url).path,'text':sanitize(workbench.locator('body').inner_text()),'failures':failures}
                # 服务端连接后首帧是约 10 秒后的 ping，固定等待 10 秒会与首帧竞争。
                deadline=time.monotonic()+20
                while time.monotonic()<deadline and not sockets[0]['closed'] and not sockets[0]['received'] and not failures:
                    workbench.wait_for_timeout(200)
                assert not sockets[0]['closed'] and sockets[0]['received']>0 and not failures,(sockets,failures)
                assert workbench.locator('.fnos-nas-button').count()==0
                assert workbench.evaluate('window.__kimiFnosPlugin === true && window.kimiFnosProjects === undefined')
                assert workbench.locator('meta[name="fnos-entry"][content="lan"]').count()==1
                assert workbench.locator('meta[name="kimi-csrf"]').count()==0
                # LAN plugin stays read-only: sidebar roots come from the native filtered /workspaces API.
                workbench.set_viewport_size({'width':1280,'height':900})
                workbench.locator('.fnos-workspace code').filter(has_text=str(project)).first.wait_for(state='attached')
                assert workbench.locator('.fnos-nas-button').count()==0
                # A write on LAN must neither fetch a CSRF token nor attach a CSRF header.
                seen_write=[]
                def lan_write_probe(route):
                    seen_write.append(route.request.headers)
                    route.fulfill(status=200,content_type='application/json',body='{"code":0,"data":{}}')
                workbench.route('**/api/v1/__lan_csrf_probe',lan_write_probe)
                tag=workbench.locator('meta[name="fnos-instance"]').get_attribute('content')
                status_code=workbench.evaluate(f"async () => (await fetch('/app/kimicode/web/instance/{tag}/api/v1/__lan_csrf_probe', {{method:'POST',body:'{{}}'}})).status")
                assert status_code==200 and seen_write and 'x-kimicode-csrf' not in seen_write[0]
                workbench.unroute('**/api/v1/__lan_csrf_probe',lan_write_probe)
                # Restricted plugin card loads manifest through the LAN static route and keeps display preference.
                workbench.locator('.side-footer-settings').click()
                workbench.get_by_role('tab',name=re.compile('^(Plugins|插件)$')).click()
                lpanel=workbench.locator('.plugins-panel')
                lpanel.locator('.pp-toolbar').wait_for()
                lcard=lpanel.locator('.fnos-plugin-card')
                with workbench.expect_response(lambda r:r.url.endswith('/_plugins/fnos/manifest.json') and r.status==200,timeout=10000):
                    lpanel.get_by_role('tab',name=re.compile('^(My plugins|我的插件)$',re.I)).click()
                    lcard.get_by_text('飞牛适配增强',exact=True).wait_for()
                lcard.get_by_text(PLUGIN_VERSION,exact=True).wait_for()
                lcard.get_by_text('内网入口：只读展示',exact=False).wait_for()
                assert not lcard.get_by_text('从飞牛新增授权',exact=True).count()
                lsetting=lcard.get_by_role('combobox')
                lsetting.select_option('hidden')
                workbench.locator('.fnos-workspace').wait_for(state='hidden')
                lsetting.select_option('collapsed')
                workbench.locator('.fnos-workspace').wait_for(state='visible')
                workbench.keyboard.press('Escape')
                lpanel.wait_for(state='hidden')
                assert not sockets[0]['closed'] and not failures and not mgmt_calls,(sockets,failures,mgmt_calls)
                cookies=visitor.cookies(lan+'/app/kimicode/web/')
                entry=next(item for item in cookies if item['name']=='kimicode_web_session')
                assert entry['httpOnly'] is True and entry['sameSite']=='Strict'
                cookie='kimicode_web_session='+entry['value']
                direct('/app/kimicode'+api+'/meta',cookie=cookie)
                # Even with a valid LAN session and forged fnOS headers, management/auth endpoints stay closed.
                for admin_path in ('/app/kimicode/api/status','/app/kimicode/api/csrf','/app/kimicode/api/plugin/fnos/state'):
                    direct(admin_path,cookie=cookie,expected=404,headers={'X-Trim-Isadmin':'true','X-Trim-Userid':'1000'})
                direct('/app/kimicode/api/plugin/fnos/projects',body='{}',cookie=cookie,expected=404,
                       headers={'X-Trim-Isadmin':'true','X-Trim-Userid':'1000'},content_type='application/json')
                direct('/app/kimicode/api/plugin/fnos/file',body='{}',cookie=cookie,expected=404,content_type='application/json')
                direct('/app/kimicode/web/api/plugin/fnos/pick-begin',body='{}',expected=401,content_type='application/json')
                direct('/app/kimicode/web/api/plugin/fnos/auth-result',body=json.dumps({'state':'e'*64,'search':'?status=success'}),cookie=cookie,expected=404,content_type='application/json')
                lan_file_dir=Path(tempfile.mkdtemp(prefix='lan-grant-'))
                outside_file=lan_file_dir/'lan-outside.txt'
                outside_file.write_text('outside')
                direct('/app/kimicode/web/api/plugin/fnos/file',body=json.dumps({'path':str(outside_file)}),cookie=cookie,expected=403,content_type='application/json')

                seen_picker_urls=[]
                def mock_lan_picker(route):
                    url=route.request.url
                    seen_picker_urls.append(url)
                    params=parse_qs(urlsplit(url).query)
                    state=params['state'][0];redirect=params['redirectUri'][0]
                    q=urlencode({'method':'pickUserFile','status':'success','appName':'kimicode','state':state,'path':json.dumps([str(outside_file)])})
                    route.fulfill(status=302,headers={'Location':redirect+('?' if '?' not in redirect else '&')+q})
                visitor.route('**/app-auth/pick-user-file?*',mock_lan_picker)
                try:
                    settle_test_dialogs(workbench)
                    workbench.evaluate("localStorage.setItem('kimicode.fnos-auth-base','https://gateway-auth.invalid:5666')")
                    workbench.evaluate("window.__lanPrevSet = new Set(document.querySelectorAll('[data-attachment-name], [data-media-att-id]'))")
                    open_nas_menu(workbench)
                    nas_row=workbench.get_by_role('menuitem',name='从飞牛选择',exact=True)
                    assert nas_row.locator('.am-desc').inner_text()=='附件'
                    start_lan_url=workbench.url
                    with workbench.expect_popup(timeout=8000) as opened_lan:
                        nas_row.click()
                    popup_lan=opened_lan.value
                    workbench.locator('.add-menu').wait_for(state='hidden')
                    workbench.wait_for_function('''() => [...document.querySelectorAll('[data-attachment-name], [data-media-att-id]')].some(n => !window.__lanPrevSet.has(n) && n.getClientRects().length > 0)''',timeout=25000)
                    workbench.locator('.fnos-notice').filter(has_text='已将 lan-outside.txt 添加到当前消息。').wait_for(state='visible',timeout=20000)
                    assert workbench.url==start_lan_url and not mgmt_calls,(workbench.url,mgmt_calls)
                    assert seen_picker_urls and urlsplit(seen_picker_urls[0]).netloc=='gateway-auth.invalid:5666',seen_picker_urls
                    query=parse_qs(urlsplit(seen_picker_urls[0]).query)
                    assert query['redirectUri'][0].endswith('/app/kimicode/web/_plugins/fnos/callback.html'),query
                    assert all(g in query['sidebarGroup'][0] for g in ('myFiles','team','external','remote')),query
                    deadline_close=time.monotonic()+8
                    while time.monotonic()<deadline_close and not popup_lan.is_closed():
                        workbench.wait_for_timeout(100)
                    direct('/app/kimicode/web/api/plugin/fnos/file',body=json.dumps({'path':str(outside_file)}),cookie=cookie,expected=403,content_type='application/json')
                    workbench.evaluate("localStorage.removeItem('kimicode.fnos-auth-base')")
                finally:
                    visitor.unroute('**/app-auth/pick-user-file?*',mock_lan_picker)
                    shutil.rmtree(lan_file_dir,ignore_errors=True)

                with closing(websocket.create_connection(lan.replace('http:','ws:')+'/app/kimicode'+api+'/ws',origin=lan,cookie=cookie,timeout=5)) as ws:
                    assert ws.getstatus()==101
                    direct('/app/kimicode/web/_logout','',cookie=cookie,expected=204)
                    try:
                        while ws.recv():pass
                    except websocket.WebSocketConnectionClosedException:pass
                direct('/app/kimicode'+api+'/meta',cookie=cookie,expected=401)
                assert_unauthorized_ws(api,cookie)
                browser.close()
            request('/api/service/stop',{},expected=204)
            request('/api/web-access',{'enabled':True,'port':5494,'auth_enabled':True,'password':'fnos-web-new-pass'},expected=204)
            api=start(version,hold=False)
            direct(lan_client,expected=303)
            log_in('fnos-web-test-pass',expected=401)
            _,login_headers=log_in('fnos-web-new-pass')
            replacement=login_headers['set-cookie'].split(';')[0]
            direct('/app/kimicode'+api+'/meta',cookie=replacement)
            request('/api/service/stop',{},expected=204)
            with sync_playwright() as tool:
                browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':390,'height':844})
                page.goto(origin+'/app/kimicode/#overview');page.locator('#web-access-enabled').uncheck()
                page.get_by_role('button',name='保存访问设置',exact=True).click()
                page.get_by_text('已开启免密内网访问，能连接此入口的人都可使用已授权工作区。',exact=True).wait_for()
                cleared=request('/api/web-access')
                assert cleared['enabled'] is True and cleared['auth_enabled'] is False and cleared['password_configured'] is False
                page.locator('#web-access-listen').uncheck()
                page.get_by_role('button',name='保存访问设置',exact=True).click()
                page.get_by_text('已关闭内网访问，旧登录会话和连接已失效。',exact=True).wait_for()
                disabled=request('/api/web-access')
                assert disabled['enabled'] is False and disabled['listening_port'] is None
                page.screenshot(path=str(shots/'web-access-disabled-mobile.png'),full_page=True)
                browser.close()
            try:
                direct('/app/kimicode/web/')
            except (ConnectionError, OSError):
                pass
            else:
                raise AssertionError('disabled LAN listener still accepted a new connection')
            api=start(version,hold=False)
            assert request('/api/web-access')['listening_port'] is None
            print('Explicit LAN enable/disable, gateway-only management, optional cookie authentication, password rotation, HTTP/WS and mobile UI passed.',flush=True)
            return api

        def dark_theme_roundtrip():
            def check_tokens(page):
                names=['--bg','--card-bg','--token-bg','--text-main','--text-sub','--text-muted','--text-dim',
                    '--primary','--primary-hover','--primary-text','--primary-soft','--success','--success-bg',
                    '--warning','--warning-bg','--danger-text','--danger-bg','--danger-fill','--danger-fill-hover','--line-strong']
                values=page.evaluate("names => Object.fromEntries(names.map(name => [name,getComputedStyle(document.documentElement).getPropertyValue(name).trim()]))",names)
                assert page.locator('meta[name="color-scheme"]').get_attribute('content')=='light dark'
                active_meta=page.locator('meta[name="theme-color"][data-active]')
                assert active_meta.count()==1 and active_meta.get_attribute('data-theme')=='dark'
                assert page.evaluate('getComputedStyle(document.documentElement).colorScheme')=='dark'
                for name in ('--text-main','--text-sub','--text-muted','--text-dim'):
                    for surface in ('--bg','--card-bg','--token-bg'):
                        ratio=contrast_ratio(values[name],values[surface])
                        assert ratio>=4.5,(name,surface,ratio,values[name],values[surface])
                for name,soft in (('--primary-text','--primary-soft'),('--success','--success-bg'),
                                  ('--warning','--warning-bg'),('--danger-text','--danger-bg')):
                    surface=composite_color(values[soft],values['--card-bg'])
                    ratio=contrast_ratio(values[name],surface)
                    assert ratio>=4.5,(name,soft,ratio,values[name],surface)
                for name in ('--primary','--primary-hover','--danger-fill','--danger-fill-hover'):
                    ratio=contrast_ratio('#ffffff',values[name])
                    assert ratio>=4.5,(name,ratio,values[name])
                boundary=composite_color(values['--line-strong'],values['--token-bg'])
                ratio=contrast_ratio(boundary,values['--token-bg'])
                assert ratio>=3,('--line-strong',ratio,boundary,values['--token-bg'])
            with sync_playwright() as tool:
                browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
                context=browser.new_context(extra_http_headers=HEADERS,viewport={'width':1440,'height':900},color_scheme='dark')
                page=context.new_page()
                for section,title in (('overview','服务概览'),('configuration','服务版本'),('authorization','项目授权'),
                                      ('providers','高级配置'),('logs','管理日志')):
                    page.goto(origin+'/app/kimicode/#'+section)
                    page.get_by_role('heading',name=title,exact=True,level=1).wait_for()
                    check_tokens(page)
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                    page.screenshot(path=str(shots/f'dark-{section}-desktop.png'),full_page=True)
                    page.set_viewport_size({'width':390,'height':844})
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'),section
                    page.screenshot(path=str(shots/f'dark-{section}-mobile.png'),full_page=True)
                    page.set_viewport_size({'width':1440,'height':900})
                page.goto(origin+'/app/kimicode/#authorization')
                page.locator('#project-path').fill(str(project))
                page.get_by_role('button',name='核对并新增工作区',exact=True).click()
                existing_dialog=page.get_by_role('dialog',name='确认已有工作区',exact=True)
                existing_dialog.wait_for()
                check_tokens(page)
                page.set_viewport_size({'width':390,'height':844})
                page.screenshot(path=str(shots/'dark-workspace-dialog-mobile.png'),full_page=True)
                existing_dialog.get_by_role('button',name='取消',exact=True).click()
                page.goto(origin+'/app/kimicode/#configuration')
                page.get_by_role('button',name='检查官方更新',exact=True).last.click()
                download=page.get_by_role('button',name=re.compile('^下载 .+-node$')).first
                download.wait_for()
                version=download.get_attribute('aria-label').removeprefix('下载 ')
                held=[]
                def hold(route):held.append(route)
                def cancel(route):
                    route.fulfill(status=204,body='')
                    held.pop(0).fulfill(status=500,content_type='application/json',body=json.dumps({'error':'download cancelled'}))
                page.route('**/api/engines/download',hold)
                page.route('**/api/engines/cancel',cancel)
                download.click()
                row=page.locator('.engine-row').filter(has_text=version)
                row.locator('.engine-download-progress').wait_for()
                page.screenshot(path=str(shots/'dark-engine-download-mobile.png'),full_page=True)
                row.get_by_role('button',name='取消下载',exact=True).click()
                page.get_by_text(f'已取消下载 {version}',exact=False).wait_for()
                page.unroute('**/api/engines/download',hold)
                page.unroute('**/api/engines/cancel',cancel)
                # 外观选择：手动覆盖即时生效并跨刷新保存，无效值安全回退到系统。
                page.goto(origin+'/app/kimicode/#providers')
                page.get_by_role('heading',name='外观',exact=True,level=2).wait_for()
                system=page.locator('input[name="theme"][value="system"]')
                light=page.locator('input[name="theme"][value="light"]')
                dark=page.locator('input[name="theme"][value="dark"]')
                assert system.is_checked() and page.evaluate('document.documentElement.dataset.theme')=='dark'
                light.check()
                assert page.evaluate('document.documentElement.dataset.theme')=='light'
                assert page.evaluate("localStorage.getItem('kimicode.theme')")=='light'
                assert page.locator('meta[name="theme-color"][data-active]').get_attribute('data-theme')=='light'
                page.screenshot(path=str(shots/'appearance-light-mobile.png'),full_page=True)
                page.reload();page.get_by_role('heading',name='外观',exact=True,level=2).wait_for()
                assert page.locator('input[name="theme"][value="light"]').is_checked()
                assert page.evaluate('document.documentElement.dataset.theme')=='light'
                dark.check()
                assert page.evaluate('document.documentElement.dataset.theme')=='dark'
                assert page.locator('meta[name="theme-color"][data-active]').get_attribute('data-theme')=='dark'
                page.screenshot(path=str(shots/'appearance-dark-mobile.png'),full_page=True)
                page.evaluate("localStorage.setItem('kimicode.theme','sepia')")
                page.reload();page.get_by_role('heading',name='外观',exact=True,level=2).wait_for()
                assert page.locator('input[name="theme"][value="system"]').is_checked()
                assert page.evaluate('document.documentElement.dataset.theme')=='dark'
                page.locator('input[name="theme"][value="light"]').check()
                page.locator('input[name="theme"][value="system"]').check()
                assert page.evaluate("localStorage.getItem('kimicode.theme')") in ('system',None)
                context.close()
                blocked=browser.new_context(extra_http_headers=HEADERS,viewport={'width':390,'height':844},color_scheme='light')
                blocked.add_init_script("Storage.prototype.setItem=()=>{throw new Error('storage blocked')}")
                blocked_page=blocked.new_page();blocked_page.goto(origin+'/app/kimicode/#providers')
                blocked_page.get_by_role('heading',name='外观',exact=True,level=2).wait_for()
                blocked_page.locator('input[name="theme"][value="dark"]').check()
                assert blocked_page.evaluate('document.documentElement.dataset.theme')=='dark'
                blocked_page.get_by_text('浏览器禁止保存，刷新后会恢复跟随系统。',exact=False).wait_for()
                blocked.close();browser.close()
            print('Dark mode and appearance selection passed five desktop/mobile sections, dialog, inline download and persistence checks.',flush=True)

        def provider_ui(api):
            model_provider=ModelProvider()
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                context=browser.new_context(extra_http_headers=HEADERS,viewport={'width':1440,'height':900},color_scheme='light')
                page=context.new_page();page.goto(origin+'/app/kimicode/#providers')
                page.get_by_role('button',name='新增供应商',exact=True).first.click()
                page.get_by_role('button',name='DeepSeek',exact=True).click()
                assert page.locator('#provider-id').input_value()=='deepseek'
                assert page.locator('#provider-base-url').input_value()=='https://api.deepseek.com/v1'
                page.locator('#provider-type').select_option('kimi')
                assert page.locator('#provider-base-url').input_value()=='https://api.moonshot.ai/v1'
                page.locator('#provider-type').select_option('openai')
                page.locator('#provider-id').fill('fnos-test-provider')
                page.locator('#provider-api-key').fill('fnos-synthetic-key')
                page.locator('#provider-base-url').fill(model_provider.base+'/v1')
                page.locator('[id^="model-"][id$="-id"]').fill('test-model')
                page.locator('[id^="model-"][id$="-context"]').fill('128000')
                assert page.get_by_text('自动推断',exact=True).is_visible()
                page.locator('.provider-advanced > summary').first.click()
                page.get_by_role('button',name='获取模型',exact=True).click()
                page.get_by_text('发现 2 个新模型',exact=True).wait_for()
                assert page.locator('.provider-discover-item').count()==2
                assert page.locator('.provider-discover-item').filter(has_text='test-model').count()==0
                page.screenshot(path=str(shots/'providers-discovery-desktop.png'),full_page=True)
                page.get_by_role('button',name='全不选',exact=True).click()
                page.locator('.provider-discover-item').filter(has_text='discovered-model').locator('input').check()
                page.get_by_role('button',name='添加所选（1）',exact=True).click()
                assert page.locator('.provider-model').count()==2
                manual=page.locator('.provider-model').first
                manual.locator('[id$="-tool_use"]').check()
                manual.locator('[id$="-thinking"]').uncheck()
                manual.locator('[id$="-effort-low"]').check()
                page.get_by_role('button',name='新增供应商',exact=True).click()
                page.get_by_text('模型“test-model”已选择思考档位，请同时声明“思考”或“始终思考”。',exact=True).wait_for()
                assert all(item['id']!='fnos-test-provider' for item in request('/api/providers')['data']['items'])
                manual.locator('[id$="-thinking"]').check()
                manual.locator('[id$="-dynamically_loaded_tools"]').check()
                for effort in ('high','max'):manual.locator(f'[id$="-effort-{effort}"]').check()
                page.get_by_role('button',name='新增供应商',exact=True).click()
                page.get_by_text('供应商“fnos-test-provider”已新增。',exact=True).wait_for()
                page.screenshot(path=str(shots/'providers-desktop-light.png'),full_page=True)
                detail=request('/api/providers/fnos-test-provider')['data']
                assert detail['base_url']==model_provider.base+'/v1' and detail['has_api_key'] is True and 'api_key' not in detail,detail
                native_detail=request(api+'/providers/fnos-test-provider',raw=True)
                assert b'fnos-synthetic-key' not in native_detail,native_detail
                native_detail=json.loads(native_detail)['data']
                assert native_detail['has_api_key'] is True and 'api_key' not in native_detail and 'apiKey' not in native_detail,native_detail
                models=request('/api/models')['data']['items']
                model=next(item for item in models if item['model']=='fnos-test-provider/test-model')
                assert model['capabilities']==['tool_use','thinking','dynamically_loaded_tools'] and model['support_efforts']==['low','high','max'],model
                discovered=next(item for item in models if item['model']=='fnos-test-provider/discovered-model')
                assert discovered['max_context_size']==256000,discovered
                page.get_by_role('button',name='编辑',exact=True).click()
                page.locator('#provider-base-url').fill(model_provider.base+'/v2')
                assert page.locator('#provider-api-key').input_value()==''
                page.get_by_role('button',name='获取模型',exact=True).click()
                page.get_by_text('供应商协议或 Base URL 已变化，请重新输入 API Key',exact=False).wait_for()
                page.locator('#provider-api-key').fill('fnos-synthetic-key')
                page.get_by_role('button',name='获取模型',exact=True).click()
                page.get_by_text('发现 1 个新模型',exact=True).wait_for()
                page.get_by_role('button',name='添加所选（1）',exact=True).click()
                assert page.locator('.provider-model').count()==3
                manual=page.locator('.provider-model').first
                assert manual.locator('[id$="-dynamically_loaded_tools"]').is_checked()
                assert manual.locator('[id$="-effort-max"]').is_checked()
                manual.locator('[id$="-dynamically_loaded_tools"]').uncheck()
                manual.locator('[id$="-effort-max"]').uncheck()
                page.get_by_role('button',name='保存更改',exact=True).click()
                page.get_by_text('供应商“fnos-test-provider”已保存。',exact=True).wait_for()
                detail=request('/api/providers/fnos-test-provider')['data']
                assert detail['base_url']==model_provider.base+'/v2' and detail['has_api_key'] is True and 'api_key' not in detail,detail
                models=request('/api/models')['data']['items']
                model=next(item for item in models if item['model']=='fnos-test-provider/test-model')
                assert model['capabilities']==['tool_use','thinking'] and model['support_efforts']==['low','high'],model
                assert any(item['model']=='fnos-test-provider/third-model' for item in models),models
                assert model_provider.paths==['/v1/models','/v2/models'],model_provider.paths
                page.reload();page.get_by_role('button',name='编辑',exact=True).click()
                manual=page.locator('.provider-model').first
                assert not manual.locator('[id$="-dynamically_loaded_tools"]').is_checked()
                assert not manual.locator('[id$="-effort-max"]').is_checked()
                assert manual.locator('[id$="-effort-low"]').is_checked() and manual.locator('[id$="-effort-high"]').is_checked()
                assert page.locator('#provider-api-key').input_value()==''
                refreshed=request(api+'/providers/fnos-test-provider:refresh',{})
                assert refreshed['code']==0 and set(refreshed['data'])=={'changed','unchanged','failed'},refreshed
                page.get_by_role('button',name='清除已存密钥',exact=True).click()
                page.get_by_role('button',name='保存更改',exact=True).click()
                page.get_by_text('供应商“fnos-test-provider”已保存。',exact=True).wait_for()
                detail=request('/api/providers/fnos-test-provider')['data']
                assert detail['has_api_key'] is False and 'api_key' not in detail,detail
                context.close()
                context=browser.new_context(extra_http_headers=HEADERS,viewport={'width':375,'height':812},color_scheme='dark',device_scale_factor=2,is_mobile=True,has_touch=True)
                page=context.new_page();page.goto(origin+'/app/kimicode/#providers')
                page.get_by_role('button',name='编辑',exact=True).click()
                page.locator('.provider-advanced > summary').first.wait_for()
                assert page.evaluate('document.documentElement.scrollWidth <= window.innerWidth'),'provider form must not overflow a 375px viewport'
                assert page.evaluate("parseFloat(getComputedStyle(document.documentElement).scrollPaddingBottom) >= 80"),'mobile navigation must leave focus scroll space'
                page.screenshot(path=str(shots/'providers-mobile-dark.png'),full_page=True)
                page.set_viewport_size({'width':320,'height':812})
                five_column_nav(page,'mobile320','dark')
                page.locator('.section-nav').screenshot(path=str(shots/'providers-nav-320-dark.png'))
                page.emulate_media(color_scheme='light')
                five_column_nav(page,'mobile320','light')
                page.locator('.section-nav').screenshot(path=str(shots/'providers-nav-320-light.png'))
                page.emulate_media(color_scheme='dark')
                page.get_by_role('button',name='删除供应商',exact=True).click()
                page.get_by_role('button',name='确认删除',exact=True).click()
                page.get_by_text('供应商“fnos-test-provider”及其模型别名已删除。',exact=True).wait_for()
                assert request('/api/providers/fnos-test-provider')['code']==40412
                context.close();browser.close();model_provider.close()

        def plugin_focus_ui():
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page()
                html='<!doctype html><html><head><title>fnOS plugin focus probe</title></head><body><div class="sidebar-actions"></div><div class=\"composer\"><div class=\"cin-wrap\"><button class=\"composer-attach\" type=\"button\" aria-haspopup=\"menu\" aria-expanded=\"false\">+</button><div class=\"add-menu\" style=\"display:none\"><div class=\"am-scroll\" role=\"menu\"><div class=\"am-entry\"><button type=\"button\" class=\"am-row\" role=\"menuitem\"><span class=\"am-icon\"><svg class=\"kw-icon\" width=\"14\" height=\"14\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"m20 12-8-8-8 8\"/></svg></span><span class=\"am-name\">文件</span><span class=\"am-desc\">上传文件</span></button></div><div class=\"am-entry\"><button type=\"button\" class=\"am-row\" role=\"menuitem\"><span class=\"am-icon\"><svg class=\"kw-icon\" width=\"14\" height=\"14\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"m20 12-8-8-8 8\"/></svg></span><span class=\"am-name\">目标</span><span class=\"am-desc\">设定目标并持续推进</span></button><kbd class=\"am-shortcut\">G</kbd></div></div></div></div><div class=\"toolbar-left\"><input class=\"file-input-hidden\" type=\"file\" multiple></div></div><script>const __attach=document.querySelector(\".composer-attach\"),__menu=document.querySelector(\".add-menu\");const __setMenu=open=>{__menu.style.display=open?\"\":\"none\";__attach.setAttribute(\"aria-expanded\",String(open));};__attach.addEventListener(\"click\",()=>__setMenu(__menu.style.display===\"none\"));__menu.addEventListener(\"keydown\",e=>{if(e.key===\"Escape\"){e.preventDefault();__setMenu(false);return;}if(e.key!==\"ArrowDown\"&&e.key!==\"ArrowUp\")return;e.preventDefault();const items=[...__menu.querySelectorAll(\"[role=menuitem]\")];const i=items.indexOf(document.activeElement);const next=e.key===\"ArrowDown\"?(i+1)%items.length:(i-1+items.length)%items.length;items[next].focus();});</script></body></html>'
                page.route('**/__plugin-focus',lambda route:route.fulfill(status=200,content_type='text/html; charset=utf-8',body=html))
                paths=['/示例/'+('长目录名'*16)+str(i) for i in range(7)]
                page.route('**/api/plugin/fnos/state',lambda route:route.fulfill(json={'authorized':bool(paths),'paths':paths}))
                page.route('**/api/csrf',lambda route:route.fulfill(json={'token':'probe-csrf-token','expires_in':1800}))
                page.goto(origin+'/__plugin-focus')
                page.add_script_tag(path=str(target/'www/plugins/fnos/client.js'))
                captured={}
                def capture_csrf(route):
                    captured[route.request.url]=route.request.headers
                    route.fulfill(status=200,json={'ok':True})
                page.route('**/__csrf-probe**',capture_csrf)
                page.evaluate('''async () => {
                  await fetch('/__csrf-probe-admin', {method: 'POST'})
                  await fetch('/app/kimicode/web/instance/probe/api/v1/__csrf-probe-wb', {method: 'POST'})
                  await fetch('/app/kimicode/api/plugin/fnos/__csrf-probe-plugin', {method: 'POST'})
                }''')
                assert 'x-kimicode-csrf' not in captured[origin+'/__csrf-probe-admin'],captured
                assert captured[origin+'/app/kimicode/web/instance/probe/api/v1/__csrf-probe-wb'].get('x-kimicode-csrf')=='probe-csrf-token'
                assert captured[origin+'/app/kimicode/api/plugin/fnos/__csrf-probe-plugin'].get('x-kimicode-csrf')=='probe-csrf-token'
                page.unroute('**/__csrf-probe**',capture_csrf)
                assert page.locator('.toolbar-left .fnos-nas-button').count()==0
                page.locator('.composer-attach').click()
                button=page.get_by_role('menuitem',name='从飞牛选择',exact=True)
                button.wait_for(state='visible');button.focus()
                assert page.evaluate("document.activeElement === document.querySelector('.fnos-nas-button')")
                assert page.locator('.am-scroll').evaluate("el => el.children.length === 3 && el.children[0].querySelector('.am-name').textContent === '文件' && el.children[1].classList.contains('fnos-nas-entry') && el.children[2].querySelector('.am-name').textContent === '目标'"), 'NAS row must be inserted after 文件 without clobbering native items'
                assert page.locator('.fnos-nas-entry .am-shortcut, .fnos-nas-entry kbd').count()==0
                assert button.locator('.am-desc').inner_text() == '附件'
                page.locator('.am-entry:not(.fnos-nas-entry) .am-row').first.focus()
                page.keyboard.press('ArrowDown')
                assert page.evaluate("document.activeElement === document.querySelector('.fnos-nas-button')")
                page.keyboard.press('ArrowDown')
                assert page.evaluate("document.activeElement && document.activeElement.textContent.includes('目标')")
                button.focus()
                page.evaluate('''() => {
                  window.__pluginButton = document.querySelector('.fnos-nas-button')
                  const unrelated = document.createElement('span')
                  unrelated.id = 'plugin-unrelated'
                  document.body.appendChild(unrelated)
                }''')
                page.wait_for_timeout(150)
                assert page.evaluate("document.activeElement === window.__pluginButton && document.querySelector('.fnos-nas-button') === window.__pluginButton"),'plugin must retain the same focused button node'
                page.set_viewport_size({'width':320,'height':568})
                summary=page.locator('.fnos-workspace summary')
                listing=page.locator('.fnos-workspace ul')
                assert summary.locator('span').inner_text()=='7' and not listing.is_visible()
                summary.press('Enter')
                listing.wait_for()
                assert listing.locator('code').all_text_contents()==paths
                assert listing.evaluate('el=>el.scrollWidth<=el.clientWidth+1 && el.scrollHeight>el.clientHeight && el.clientHeight<=innerHeight/4+1')
                page.evaluate("document.querySelector('.sidebar-actions').remove()")
                summary.wait_for(state='detached')
                page.evaluate("document.body.insertAdjacentHTML('afterbegin','<div class=sidebar-actions></div>')")
                listing.wait_for()
                summary.focus()
                paths.pop()
                page.evaluate("window.dispatchEvent(new Event('online'))")
                summary.get_by_text('6',exact=True).wait_for()
                assert summary.evaluate('el=>document.activeElement===el') and listing.locator('code').all_text_contents()==paths
                paths.clear()
                page.evaluate("window.dispatchEvent(new Event('online'))")
                summary.wait_for(state='detached')
                assert not button.count() and not listing.count()
                assert page.locator('.am-entry').count()==2, 'clearing authorizations must only remove the plugin row and leave native menu rows intact'
                page.reload()
                check_plugin_reconnect(page, target/'www/plugins/fnos/client.js')
                browser.close()
            print('Packaged fnOS plugin preserves keyboard focus across unrelated DOM mutations.',flush=True)

        def plugin_lan_mode_ui():
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page();page.set_default_timeout(8000)
                html=('<!doctype html><html><head><meta name="fnos-entry" content="lan">'
                      '<meta name="fnos-instance" content="abcd"><meta name="fnos-web" content="npm"></head><body>'
                      '<div class="sidebar-actions"></div>'
                      '<div class="app mobile"><div class="con mobile"><div class="composer"><div class="composer-card">'
                      '<div class="add-menu" style="display:none"><div class="am-scroll" role="menu">'
                      '<div class="am-entry"><button type="button" class="am-row" role="menuitem"><span class="am-name">文件</span></button></div>'
                      '</div></div>'
                      '<div class="toolbar-left"><button class="composer-attach" type="button">+</button>'
                      '<input class="file-input-hidden" type="file"></div></div></div></div></div>'
                      '<div class="plugins-panel"><div class="pp-toolbar">'
                      '<button role="tab" aria-selected="false">市场</button><button role="tab" aria-selected="true">我的插件</button>'
                      '</div><div class="pp-view"><div class="ui-empty">empty</div></div></div></body></html>')
                page.route('**/__plugin-lan',lambda route:route.fulfill(status=200,content_type='text/html; charset=utf-8',body=html))
                mgmt=[];manifest_hits=[];ws_mode={'status':200}
                def on_request(route):
                    url=route.request.url
                    if '/app/kimicode/api/' in url or '/app-auth/' in url:
                        mgmt.append(url);route.fulfill(status=418,body='unexpected management call');return
                    route.fallback()
                page.route('**/*',on_request)
                def workspaces(route):
                    if ws_mode['status']==200:
                        route.fulfill(json={'code':0,'data':{'items':[
                            {'id':'w1','root':'/vol1/a','additional_dirs':[]},
                            {'id':'w2','root':'/vol1/b','host_id':'remote'},
                            {'id':'w3','root':'/vol1/a','additional_dirs':[]},
                        ]}})
                    else:
                        route.fulfill(status=409,json={'code':'conflict'})
                page.route('**/instance/abcd/api/v1/workspaces',workspaces)
                def manifest(route):
                    manifest_hits.append(route.request.url)
                    route.fulfill(json={'id':'fnos','name':'飞牛适配增强','version':'9.9.9','description':'probe'})
                page.route('**/web/_plugins/fnos/manifest.json',manifest)
                page.goto(origin+'/__plugin-lan')
                page.add_script_tag(path=str(target/'www/plugins/fnos/client.js'))
                page.locator('.fnos-workspace code').filter(has_text='/vol1/a').wait_for(state='attached')
                page.locator('.fnos-plugin-card').get_by_text('v9.9.9',exact=True).wait_for()
                page.locator('.fnos-plugin-card').get_by_text('内网入口：只读展示',exact=False).wait_for()
                assert page.locator('.fnos-workspace code').all_text_contents()==['/vol1/a']
                assert page.locator('.toolbar-left .fnos-nas-button').count()==0
                assert page.locator('.fnos-nas-button').count()==1 and not page.locator('.fnos-nas-button').is_visible()
                assert page.locator('.fnos-nas-button .am-name').inner_text()=='从飞牛选择'
                assert page.locator('.fnos-nas-button .am-desc').inner_text()=='附件'
                assert page.evaluate('window.__kimiFnosPlugin === true && window.kimiFnosProjects === undefined')
                assert page.locator('.ui-empty').is_hidden() and len(manifest_hits)==1
                page.evaluate("window.dispatchEvent(new Event('online'));document.dispatchEvent(new Event('visibilitychange'))")
                page.wait_for_timeout(350)
                assert not mgmt,mgmt
                ws_mode['status']=409
                page.evaluate("window.dispatchEvent(new Event('online'))")
                page.locator('.fnos-notice-reopen').wait_for(state='visible')
                assert page.evaluate("document.querySelector('meta[name=\"fnos-instance\"]').hasAttribute('data-expired')")
                page.wait_for_function("document.querySelectorAll('.fnos-nas-button').length === 0")
                assert not mgmt,mgmt
                page.add_script_tag(path=str(target/'www/plugins/fnos/projects.js'))
                page.wait_for_timeout(200)
                assert page.locator('.fnos-project-picker').count()==0 and not mgmt,mgmt
                browser.close()
            print('LAN plugin mode serves filtered read-only roots, card manifest, 409 expiry, and zero management calls.',flush=True)

        def plugin_fallback_reload_ui():
            # 202 means the backend already finished the fallback restart synchronously.
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page();page.set_default_timeout(8000)
                html=('<!doctype html><html><head><meta name="fnos-instance" content="old-inst">'
                      '<meta name="kimi-csrf" content="probe-token"></head>'
                      '<body><div class="sidebar-actions"></div></body></html>')
                status_calls=[];auth_posts=[];events=[]
                page.route('**/__plugin-202',lambda route:route.fulfill(status=200,content_type='text/html; charset=utf-8',body=html))
                def on_status(route):
                    status_calls.append(route.request.url);events.append('status')
                    route.fulfill(json={'service':'running','projects':[]})
                page.route('**/api/status',on_status)
                def on_auth(route):
                    auth_posts.append(route.request.post_data);events.append('projects')
                    route.fulfill(status=202,body='')
                page.route('**/api/plugin/fnos/projects',on_auth)
                page.route('**/app/kimicode/web/',lambda route:route.fulfill(
                    status=200,content_type='text/html',body='<html><body>reloaded-after-202</body></html>'))
                page.on('dialog',lambda d:d.accept())
                page.goto(origin+'/__plugin-202')
                page.add_script_tag(path=str(target/'www/plugins/fnos/client.js'))
                page.wait_for_function('!!window.kimiFnosProjects')
                try:
                    page.evaluate("window.kimiFnosProjects.prepareProject({name:'demo',dirs:['/vol1/new']},['/vol1/new'],[],()=>{})")
                except Exception:
                    pass  # Navigation to the reloaded page can tear down the evaluation context.
                page.get_by_text('reloaded-after-202',exact=True).wait_for()
                saved=page.evaluate("JSON.parse(sessionStorage.getItem('kimicode.fnos-project-resume')||'null')")
                assert saved and saved['name']=='demo' and saved['dirs']==['/vol1/new'] and saved['roots']==['/vol1/new'],saved
                assert saved['instance']=='old-inst' and len(auth_posts)==1 and events==['status','projects'],(saved,auth_posts,status_calls,events)
                browser.close()
            print('202 fallback restart reloads directly and preserves the draft for resume without status polling.',flush=True)

        def plugin_picker_flow_ui():
            from urllib.parse import urlencode as _urlencode
            fixture=('<!doctype html><html><head><meta name="fnos-instance" content="abcd"></head><body>'
                     '<div class="sidebar-actions"></div><input id="draft" value="draft-keep">'
                     '<div class="composer"><div class="cin-wrap"><button class="composer-attach" type="button" aria-haspopup="menu" aria-expanded="false">+</button><div class="add-menu" style="display:none"><div class="am-scroll" role="menu"><div class="am-entry"><button type="button" class="am-row" role="menuitem"><span class="am-icon"><svg class="kw-icon" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m20 12-8-8-8 8"/></svg></span><span class="am-name">文件</span><span class="am-desc">上传文件</span></button></div><div class="am-entry"><button type="button" class="am-row" role="menuitem"><span class="am-icon"><svg class="kw-icon" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m20 12-8-8-8 8"/></svg></span><span class="am-name">目标</span><span class="am-desc">设定目标并持续推进</span></button><kbd class="am-shortcut">G</kbd></div></div></div></div><div class="toolbar-left"><input class="file-input-hidden" type="file" multiple></div></div>'
                     + '<script>const __attach=document.querySelector(".composer-attach"),__menu=document.querySelector(".add-menu");const __setMenu=open=>{__menu.style.display=open?"":"none";__attach.setAttribute("aria-expanded",String(open));};__attach.addEventListener("click",()=>__setMenu(__menu.style.display==="none"));__menu.addEventListener("keydown",e=>{if(e.key==="Escape"){e.preventDefault();__setMenu(false);return;}if(e.key!=="ArrowDown"&&e.key!=="ArrowUp")return;e.preventDefault();const items=[...__menu.querySelectorAll("[role=menuitem]")];const i=items.indexOf(document.activeElement);const next=e.key==="ArrowDown"?(i+1)%items.length:(i-1+items.length)%items.length;items[next].focus();});</script>'
                     + '<script>window.lastTypes=[];'
                     'document.querySelector("input.file-input-hidden").addEventListener("change",e=>{'
                     'for(const f of e.target.files){window.lastTypes.push(f.name+":"+f.type);'
                     'const s=document.createElement("span");s.className="attachment-pill";'
                     'if(/\\.(png|jpe?g|webp)$/i.test(f.name))s.setAttribute("data-media-att-id","m-"+f.name);'
                     'else s.setAttribute("data-attachment-name",f.name);s.textContent=f.name;document.body.appendChild(s);}});</script>'
                     '</body></html>')
            pick_state={'paths':['/vol1/pics/a.jpg','/vol1/docs/b.pdf','/vol1/secret/denied.txt'],'mode':'success'}
            def mock_picker(route):
                if pick_state['mode']=='hold':
                    route.fulfill(status=200,content_type='text/html',body='<title>picker-open</title><body>picker open</body>')
                    return
                params=parse_qs(urlsplit(route.request.url).query)
                state=params['state'][0];redirect=params['redirectUri'][0]
                q=_urlencode({'method':'pickUserFile','status':pick_state['mode'],'appName':'kimicode',
                              'state':state,'path':json.dumps(pick_state['paths'])})
                target=redirect+('&' if '?' in redirect else '?')+q
                route.fulfill(status=302,headers={'Location':target})
            def mock_files(route):
                path=json.loads(route.request.post_data)['path']
                if path.endswith('denied.txt'):
                    route.fulfill(status=403,json={'error':'NAS 文件不在已授权工作区内'})
                else:
                    route.fulfill(status=200,body=('data:'+path).encode(),headers={'Content-Type':'application/octet-stream'})
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                context=browser.new_context(viewport={'width':1280,'height':900},extra_http_headers=HEADERS)
                context.route('**/__plugin-pick',lambda route:route.fulfill(status=200,content_type='text/html; charset=utf-8',body=fixture))
                context.route('**/api/plugin/fnos/state',lambda route:route.fulfill(json={'authorized':True,'paths':['/vol1/proj'],'instance':'abcd'}))
                context.route('**/api/csrf',lambda route:route.fulfill(json={'token':'pick-csrf','expires_in':1800}))
                context.route('**/app-auth/pick-user-file?*',mock_picker)
                context.route('**/api/plugin/fnos/file',mock_files)
                page=context.new_page();page.set_default_timeout(12000)
                page.goto(origin+'/__plugin-pick')
                page.add_script_tag(path=str(target/'www/plugins/fnos/client.js'))
                button=page.locator('.fnos-nas-button').first
                button.wait_for(state='attached')
                assert not button.is_visible(), 'NAS entry must stay inside the closed native menu'
                open_nas_menu(page)
                assert button.is_visible()
                assert button.evaluate("el => el.closest('.fnos-nas-entry').previousElementSibling.querySelector('.am-name').textContent === '文件'")
                start_url=page.url
                with page.expect_popup(timeout=5000) as opened:
                    button.click()
                popup=opened.value
                page.locator('.add-menu').wait_for(state='hidden')
                assert page.evaluate("document.querySelector('.composer-attach').getAttribute('aria-expanded')")=='false', 'picking must close the native + menu'
                page.locator('.fnos-notice').filter(has_text='已添加 2 个文件').wait_for(state='visible',timeout=20000)
                page.locator('.attachment-pill').first.wait_for(state='attached')
                page.wait_for_function('window.lastTypes.length === 2')
                assert page.url==start_url,'picker must not navigate the workbench page'
                assert page.locator('#draft').input_value()=='draft-keep'
                types=page.evaluate('window.lastTypes')
                assert 'a.jpg:image/jpeg' in types,types
                assert page.locator('[data-attachment-name="b.pdf"]').count()==1
                assert page.locator('[data-attachment-name="denied.txt"]').count()==0
                assert '1 个未添加' in page.locator('.fnos-notice').inner_text()
                open_nas_menu(page)
                assert button.is_visible() and not button.is_disabled()
                assert popup.is_closed(),'callback must close the popup'
                # Manual popup close cancels silently and re-enables the button for retry.
                page.locator('.fnos-notice-close').click()
                pick_state['mode']='hold'
                open_nas_menu(page)
                with page.expect_popup(timeout=5000) as opened2:
                    button.click()
                page.locator('.add-menu').wait_for(state='hidden')
                popup2=opened2.value
                popup2.close()
                deadline=time.monotonic()+5
                while time.monotonic()<deadline and button.is_disabled():page.wait_for_timeout(100)
                assert not button.is_disabled(),'closing popup must re-enable the NAS button'
                assert not page.locator('.fnos-notice[data-tone="error"]').count(),'manual cancel must not show error toast'

                # fnOS App WebView uses an in-page iframe overlay, never window.open or full-page navigation.
                appctx=browser.new_context(viewport={'width':390,'height':844},locale='zh-CN',has_touch=True,extra_http_headers=HEADERS,
                    user_agent='Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 FNAppType/Android FNAppVer/1.38.0')
                appctx.route('**/__plugin-pick',lambda route:route.fulfill(status=200,content_type='text/html; charset=utf-8',body=fixture))
                appctx.route('**/api/plugin/fnos/state',lambda route:route.fulfill(json={'authorized':True,'paths':['/vol1/proj'],'instance':'abcd'}))
                appctx.route('**/api/csrf',lambda route:route.fulfill(json={'token':'pick-csrf','expires_in':1800}))
                appctx.route('**/api/plugin/fnos/file',mock_files)
                apage=appctx.new_page();apage.set_default_timeout(12000)
                apage.goto(origin+'/__plugin-pick')
                apage.add_script_tag(path=str(target/'www/plugins/fnos/client.js'))
                open_nas_menu(apage)
                abutton=apage.locator('.fnos-nas-button').first
                abutton.tap()
                apage.locator('.add-menu').wait_for(state='hidden')
                apage.locator('.fnos-pick-overlay iframe.fnos-pick-frame').wait_for(state='visible')
                assert len(appctx.pages)==1,'App surface must not open a popup tab'
                apage.wait_for_function("() => document.querySelector('.fnos-pick-frame')?.src.includes('/app-auth/pick-user-file')")
                apage.evaluate('''() => {
                    const f=document.querySelector('.fnos-pick-frame')
                    const u=new URL(f.src)
                    const state=u.searchParams.get('state')
                    const redirect=u.searchParams.get('redirectUri')
                    if (new URL(redirect).pathname !== '/app/kimicode/plugins/fnos/callback.html') throw new Error('unexpected callback uri '+redirect)
                    for (const group of ['myFiles','team','external','remote']) {
                        if (!u.searchParams.get('sidebarGroup').includes(group)) throw new Error('missing sidebar group '+group)
                    }
                    const q=new URLSearchParams({method:'pickUserFile',status:'success',appName:'kimicode',state,path:JSON.stringify(['/vol1/pics/a.jpg'])})
                    f.src=redirect+'?'+q.toString()
                }''')
                apage.locator('.fnos-pick-overlay').wait_for(state='detached',timeout=10000)
                apage.locator('[data-media-att-id]').first.wait_for(state='attached')
                apage.locator('.fnos-notice').get_by_text('已将 a.jpg 添加到当前消息。',exact=True).wait_for()
                assert apage.url.endswith('/__plugin-pick')
                browser.close()
            print('NAS picker popup/App iframe callbacks run under strict CSP without page reload, support multi-pick and partial failure.',flush=True)

        def plugin_native_bridge_ui():
            html=('<!doctype html><html><head><meta charset="utf-8"><meta name="fnos-instance" content="abcd">'
                  '<meta name="kimi-csrf" content="bridge-csrf"></head><body>'
                  '<div class="sidebar-actions"></div>'
                  '<div class="composer"><div class="cin-wrap">'
                  '<button class="composer-attach" type="button" aria-haspopup="menu" aria-expanded="false">+</button>'
                  '<div class="add-menu" style="display:none"><div class="am-scroll" role="menu">'
                  '<div class="am-entry"><button type="button" class="am-row" role="menuitem"><span class="am-icon">+</span><span class="am-name">文件</span><span class="am-desc">上传文件</span></button></div>'
                  '<div class="am-entry"><button type="button" class="am-row" role="menuitem"><span class="am-icon">?</span><span class="am-name">目标</span><span class="am-desc">目标</span></button></div>'
                  '</div></div></div><div class="toolbar-left"><input class="file-input-hidden" type="file" multiple></div></div>'
                  '<script>window.lastTypes=[];'
                  'document.querySelector("input.file-input-hidden").addEventListener("change",e=>{'
                  'for(const f of e.target.files){window.lastTypes.push(f.name+":"+f.type);'
                  'const s=document.createElement("span");s.className="attachment-pill";'
                  'if(/\\.(png|jpe?g|webp)$/i.test(f.name))s.setAttribute("data-media-att-id","m-"+f.name);'
                  'else s.setAttribute("data-attachment-name",f.name);s.textContent=f.name;document.body.appendChild(s);}});'
                  'const __attach=document.querySelector(".composer-attach"),__menu=document.querySelector(".add-menu");'
                  'const __setMenu=open=>{__menu.style.display=open?"":"none";__attach.setAttribute("aria-expanded",String(open));};'
                  '__attach.addEventListener("click",()=>__setMenu(__menu.style.display==="none"));'
                  '__menu.addEventListener("keydown",e=>{if(e.key==="Escape")__setMenu(false);});'
                  '</script></body></html>')
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                context=browser.new_context(viewport={'width':390,'height':844},has_touch=True,locale='zh-CN',
                    user_agent='Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 FNAppType/Android FNAppVer/1.38.0')
                context.route('**/__plugin-native',lambda route:route.fulfill(status=200,content_type='text/html; charset=utf-8',body=html))
                context.route('**/api/plugin/fnos/state',lambda route:route.fulfill(json={'authorized':True,'paths':['/vol1/proj'],'instance':'abcd'}))
                context.route('**/api/csrf',lambda route:route.fulfill(json={'token':'bridge-csrf','expires_in':1800}))
                file_posts=[];auth_pages=[]
                def mock_file(route):
                    file_posts.append(route.request.headers)
                    body=b'png-native-bytes' if route.request.post_data and 'p1.png' in route.request.post_data else b'txt-native-bytes'
                    route.fulfill(status=200,body=body,headers={'Content-Type':'application/octet-stream'})
                context.route('**/api/plugin/fnos/file',mock_file)
                page=context.new_page();page.set_default_timeout(12000)
                page.on('request',lambda r:auth_pages.append(r.url) if '/app-auth/' in r.url else None)
                page.goto(origin+'/__plugin-native')
                page.evaluate('''() => {
                    window.__bridgeCalls = [];
                    window.__bridgeMode = 'paths';
                    const wrap = obj => JSON.stringify({ result: JSON.stringify(obj) });
                    window.flutter_inappwebview = {
                        callHandler(method, ...args) {
                            window.__bridgeCalls.push({ method, args });
                            if (method === 'getAppMessage') return Promise.resolve(wrap({ appApi: 'v1.2', appVersion: '1.38.0' }));
                            if (method === 'pickUserFile') {
                                const mode = window.__bridgeMode;
                                if (mode === 'paths') return Promise.resolve(wrap({ code: 0, msg: '', data: ['/vol1/pics/p1.png', '/vol2/docs/p2.txt'] }));
                                if (mode === 'cancel1') return Promise.resolve(wrap({ code: 1, msg: 'Operation failed', data: [] }));
                                if (mode === 'cancel0') return Promise.resolve(wrap({ code: 0, data: [] }));
                            }
                            return Promise.resolve(null);
                        }
                    };
                }''')
                page.add_script_tag(path=str(target/'www/plugins/fnos/client.js'))
                page.wait_for_function("window.__bridgeCalls.some(c => c.method === 'getAppMessage')")
                page.wait_for_timeout(120)
                assert page.locator('.toolbar-left .fnos-nas-button').count()==0
                open_nas_menu(page)
                button=page.get_by_role('menuitem',name='从飞牛选择',exact=True)
                button.tap()
                page.locator('.fnos-notice').get_by_text('已将 2 个文件添加到当前消息。',exact=True).wait_for(timeout=15000)
                page.wait_for_function('window.lastTypes.length === 2')
                assert page.locator('.add-menu').is_hidden(), 'native menu must close on pick'
                assert len(context.pages)==1 and page.locator('.fnos-pick-overlay').count()==0, 'native bridge must not open popup or iframe'
                assert not auth_pages, f'native bridge must not open web /app-auth page: {auth_pages}'
                params=page.evaluate("JSON.parse(window.__bridgeCalls.filter(c=>c.method==='pickUserFile').pop().args[0])")
                assert params['directory'] is False and params['multiple'] is True
                assert all(group in params['sidebarGroup'] for group in ('myFiles','team','external','remote','favorites')),params
                assert len(file_posts)==2 and all(h.get('x-kimicode-csrf')=='bridge-csrf' for h in file_posts),file_posts
                assert page.evaluate("document.querySelector('.fnos-nas-button .am-name').textContent")=='从飞牛选择'

                page.locator('.fnos-notice-close').click()
                for mode, expected_calls in (('cancel1', 2), ('cancel0', 3)):
                    page.evaluate(f"window.__bridgeMode = '{mode}'")
                    open_nas_menu(page)
                    page.get_by_role('menuitem',name='从飞牛选择',exact=True).tap()
                    page.wait_for_function(f"window.__bridgeCalls.filter(c => c.method === 'pickUserFile').length === {expected_calls}")
                    page.wait_for_timeout(250)
                    assert page.evaluate('window.lastTypes.length')==2 and len(file_posts)==2
                    assert not auth_pages and page.locator('.fnos-pick-overlay').count()==0
                    assert page.locator('.fnos-notice[data-tone="error"]').count()==0, mode
                    assert page.evaluate("document.querySelector('.fnos-nas-button').disabled") is False
                assert len(context.pages)==1
                browser.close()
            print('Native flutter_inappwebview pickUserFile bridge returns authorized paths with CSRF upload, and host cancel shapes stay silent.',flush=True)

        def provider_regression_ui(api):
            model_provider=ModelProvider()
            created=request('/api/providers',{
                'id':'noop-provider','type':'openai','api_key':'fnos-synthetic-key','base_url':model_provider.base+'/v1',
                'models':[{'model':'noop-model','max_context_size':128000,'capabilities':['thinking'],
                           'support_efforts':['medium']}]
            },expected=201)
            assert created['code']==0,created
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':1280,'height':900})
                page.goto(origin+'/app/kimicode/#providers')
                pending_details=[]
                def delay_detail(route):
                    if route.request.method=='GET':pending_details.append(route)
                    else:route.continue_()
                page.route('**/api/providers/noop-provider',delay_detail)
                row=page.locator('.provider-row').filter(has_text='noop-provider')
                row.get_by_role('button',name='编辑',exact=True).click()
                page.get_by_role('button',name='新增供应商',exact=True).first.click()
                page.locator('#provider-id').fill('draft-preserved')
                pending_details.pop().continue_()
                page.wait_for_timeout(500)
                assert page.locator('#provider-id').input_value()=='draft-preserved','late edit response must not replace a new draft'
                page.get_by_role('button',name='取消',exact=True).click()
                page.unroute('**/api/providers/noop-provider',delay_detail)

                page.get_by_role('button',name='新增供应商',exact=True).first.click()
                page.locator('#provider-id').fill('stale-discovery')
                page.locator('#provider-api-key').fill('fnos-synthetic-key')
                page.locator('#provider-base-url').fill(model_provider.base+'/v1')
                pending_discoveries=[]
                def delay_first_discovery(route):
                    pending_discoveries.append(route)
                page.route('**/api/providers:discover',delay_first_discovery)
                with page.expect_request('**/api/providers:discover'):
                    page.get_by_role('button',name='获取模型',exact=True).click()
                page.locator('#provider-base-url').fill(model_provider.base+'/v2')
                pending_discoveries.pop().continue_()
                page.wait_for_timeout(700)
                assert page.locator('.provider-discover-panel').count()==0,'connection edit must invalidate old model results'
                page.unroute('**/api/providers:discover',delay_first_discovery)
                with page.expect_response('**/api/providers:discover'):
                    page.get_by_role('button',name='获取模型',exact=True).click()
                page.locator('.provider-discover-panel').wait_for(state='visible')
                assert page.locator('.provider-discover-panel').get_by_text('third-model',exact=True).is_visible()
                page.get_by_role('button',name='取消',exact=True).click()

                row=page.locator('.provider-row').filter(has_text='noop-provider')
                row.get_by_role('button',name='编辑',exact=True).click()
                page.get_by_role('button',name='删除供应商',exact=True).click()
                deleted=[]
                def delay_save(route):
                    if route.request.method=='DELETE':deleted.append(route.request.url)
                    if route.request.method=='PUT':time.sleep(.7)
                    route.continue_()
                page.route('**/api/providers/noop-provider',delay_save)
                page.get_by_role('button',name='保存更改',exact=True).click()
                confirm=page.get_by_role('button',name='确认删除',exact=True)
                assert confirm.is_disabled(),'saving must disable delete confirmation'
                confirm.evaluate('button => button.click()')
                page.get_by_text('供应商“noop-provider”已保存。',exact=True).wait_for()
                assert not deleted,deleted
                page.unroute('**/api/providers/noop-provider',delay_save)
                browser.close()
            request('/api/providers/noop-provider',method='DELETE',expected=204)
            model_provider.close()
            print('Provider draft/discovery races and save-delete exclusion passed.',flush=True)

        def a2a_chat(api, model):
            alias='a2a-probe-provider/'+model
            created=request(api+'/sessions',{'metadata':{'cwd':str(project)},'agent_config':{'model':alias,'thinking':'low','permission_mode':'manual'}})
            assert created['code']==0,created
            sid=created['data']['id']
            submitted=request(api+f'/sessions/{sid}/prompts',{'content':[{'type':'text','text':'只回复两个字：收到'}],'thinking':'low','permission_mode':'manual'})
            assert submitted['data']['status'] in ('running','queued','failed'),submitted
            deadline=time.monotonic()+120
            while time.monotonic()<deadline:
                detail=request(api+'/sessions/'+sid)['data']
                if detail.get('last_turn_outcome') in ('completed','failed','interrupted'):break
                time.sleep(.25)
            assert detail.get('last_turn_outcome')=='completed',detail
            turns=request(api+f'/sessions/{sid}/agents/main/turns')['data']
            text=json.dumps(turns,ensure_ascii=False)
            assert '收到' in text,'Kimi session did not return the expected A2A reply'
            request(api+'/sessions:archive',{'ids':[sid]})
            print('Kimi session through the discovered A2A provider completed and returned 收到; test session archived.',flush=True)

        def attachment_environment_roundtrip(api, model):
            report=b'# Report\n\nFNOS_ATTACHMENT_READ_OK\n'
            boundary='----kimicode-fnOS-markdown-test'
            multipart=(f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="report.md"\r\n'
                       'Content-Type: text/markdown\r\n\r\n').encode()+report+f'\r\n--{boundary}--\r\n'.encode()
            uploaded=request(api+'/files',multipart,content_type=f'multipart/form-data; boundary={boundary}')['data']
            alias=model
            created=request(api+'/sessions',{'metadata':{'cwd':str(project)},'agent_config':{'model':alias,'thinking':'low','permission_mode':'manual'}})
            assert created['code']==0,created
            sid=created['data']['id']
            content=[
                {'type':'file','file_id':uploaded['id'],'name':'report.md','media_type':'text/markdown','size':len(report)},
                {'type':'text','text':'请用工具读取附件 report.md，然后只回复附件中的 FNOS_ 开头哨兵词。'},
            ]
            submitted=request(api+f'/sessions/{sid}/prompts',{'content':content,'thinking':'low','permission_mode':'manual'})
            assert submitted['data']['status'] in ('running','queued','failed'),submitted
            deadline=time.monotonic()+15
            persisted=cache/'tmp'/'kimi-code'/'attachments'
            stored=None
            while time.monotonic()<deadline:
                if persisted.is_dir():
                    stored=next((item for item in persisted.iterdir() if item.is_file() and item.read_bytes()==report),None)
                if stored is not None:break
                time.sleep(.1)
            assert stored is not None,'prompt attachment did not persist across environment leases'
            reader=subprocess.run([root/'cmd/kimi-code-sandbox','--tmp-root',scratch,'--shared-tmp',cache/'tmp'/'kimi-code',
                '--project',project,'--','/bin/sh','-c','cat "$1"','probe',f'/tmp/kimi-code/attachments/{stored.name}'],
                env={'PATH':'/usr/bin:/bin','KIMI_CODE_CACHE_DIR':str(cache)},capture_output=True,timeout=20)
            assert reader.returncode==0 and reader.stdout==report,(reader.returncode,reader.stdout,reader.stderr)
            detail=request(api+'/sessions/'+sid)['data']
            if detail.get('last_turn_outcome') is None:
                request(api+f'/sessions/{sid}:cancel',{})
            request(api+f'/sessions/{sid}:delete',{})
            request(api+'/files/'+uploaded['id'],method='DELETE')
            print('Real Kimi prompt persisted a Markdown attachment and a fresh fnOS executor read its exact body from the same path.',flush=True)

        def native_management_roundtrip(api, sessions, ids):
            if not search_available(request, api):
                request(api+'/search',{'query':'candidate'},expected=404,raw=True)
                print('Global search absent from OpenAPI and confirmed by HTTP 404.',flush=True)
            else:
                search=request(api+'/search',{'query':'candidate'})
                assert search['code']==0,search
                assert all(item['session_id'] in sessions for item in search['data']['items']),search
            request(api+'/search',{'query':'candidate','container':{'session_id':'missing'}},expected=403)

            second_id=ids[str(second)];config_dir=second/'config-dir';config_dir.mkdir()
            renamed=request(api+f'/workspaces/{second_id}',{'name':'Renamed project','additional_dirs':[str(config_dir)]},method='PATCH')
            assert renamed['code']==0 and renamed['data']['name']=='Renamed project',renamed
            primary=request(api+f'/workspaces/{second_id}/primary',{'path':str(second)})
            assert primary['code']==0,primary
            restored=request(api+f'/workspaces/{second_id}',{'name':'project-two','additional_dirs':[]},method='PATCH')
            assert restored['code']==0,restored
            added=request(api+'/workspaces',{'root':str(second),'idempotency_key':'candidate-native-add'})
            assert added['code']==0,added
            dirs=request(api+'/workspaces/project-config-dirs?'+urlencode({'root':str(second)}))
            assert dirs['code']==0,dirs
            request(api+'/workspaces/missing',{'name':'invalid'},method='PATCH',expected=403)

            request(api+'/capabilities/not-a-capability:request-permissions',{})
            host=request(api+'/hosts/candidate-host',{'host':'127.0.0.1','name':'Candidate','enabled':False},method='PUT')
            assert host['code']==0,host
            assert any(item['id']=='candidate-host' for item in request(api+'/hosts')['data']['hosts'])
            request(api+'/hosts/candidate-host',method='DELETE')

            server={'name':'candidate-stdio','transport':'stdio','command':'node','args':['server.js'],
                    'env':{'FNOS_MCP_TEST':'synthetic-value'},'cwd':str(project),'enabled':False}
            added=request(api+'/mcp/servers',server)
            assert added['code']==0,added
            listed=request(api+'/mcp/servers')['data']
            saved=next(item for item in listed if item['name']=='candidate-stdio')
            assert saved['config']['command']==str(root/'cmd/kimi-code-sandbox'),saved
            assert saved['config']['args'][-2:]==['node','server.js'],saved
            assert not saved['config'].get('env') and 'FNOS_MCP_TEST=synthetic-value' not in json.dumps(saved),saved
            assert saved['config']['envKeys']==['FNOS_MCP_TEST'] and 'FNOS_MCP_TEST' in saved['config']['args'],saved
            updated=request(api+'/mcp/servers/candidate-stdio',saved['config'],method='PUT')
            assert updated['code']==0,updated
            stored_mcp=(root/'private'/'kimi'/'mcp.json').read_text()
            assert 'FNOS_MCP_TEST=synthetic-value' in stored_mcp,'redacted MCP round-trip must preserve stored env'
            invalid=server|{'command':str(root/'cmd/kimi-code-sandbox'),'args':['--project','/outside','--','/bin/true']}
            request(api+'/mcp/servers',invalid,expected=403)
            request(api+'/mcp/servers::test',{'server':invalid},expected=403)
            request(api+'/mcp/servers/candidate-stdio',invalid,method='PUT',expected=403)
            request(api+'/mcp/servers/candidate-stdio',method='DELETE')
            request(api+'/mcp/servers',server|{'cwd':'/outside'},expected=403)

            assert request(api+'/remote-control')['code']==0
            assert request(api+'/remote-control',{'enabled':False})['code']==0
            request(api+'/remote-control',{'enabled':True},expected=403)
            request(api+'/remote-control',{'enabled':'yes'},expected=403)
            request(api+'/oauth/logout',{},expected=403)
            request(api+'/feedback/1/attachments/session',{'session_id':'missing'},expected=403)

            global_agents=root/'private'/'kimi'/'AGENTS.md'
            query=urlencode({'path':str(global_agents),'revision':'missing'})
            written=request(api+'/fs:content?'+query,b'# Candidate global agents\n',method='PUT',content_type='text/plain')
            assert written['code']==0,written
            assert request(api+'/fs:content?'+urlencode({'path':str(global_agents)}),raw=True)==b'# Candidate global agents\n'
            query=urlencode({'path':str(global_agents),'revision':written['data']['revision']})
            request(api+'/fs:content?'+query,b'',method='PUT',content_type='text/plain')
            request(api+'/fs:content?path=%2Foutside%2Fsecret',raw=True,expected=403)
            print('Search scope checks, workspace CRUD, capabilities, SSH, sandboxed MCP, remote-control default-off and scoped global AGENTS.md passed.',flush=True)

        def gateway_protocol_roundtrip(api, sessions):
            sid=sessions[0]
            service=api.removesuffix('/api/v1')
            assert request(service+'/openapi.json')['openapi'].startswith('3.')
            assert request(service+'/asyncapi.json')['asyncapi'].startswith('3.')
            request(service+'/openapi.json',{},expected=405)
            assert request(api+'/hosts:ssh-hosts')['code']==0
            assert request(api+'/hosts:connect',{'id':'not-configured'})['code']!=0
            request(api+'/hosts:copy-providers',{'id':'not-configured'},expected=403)
            request(api+'/hosts/not-configured/proxy/api/v1/config',{},expected=403)
            for route in ('/feedback','/feedback/session-archives','/feedback/1/attachments/session'):
                request(api+route,{'session_id':'not-owned'},expected=403)
            request(api+f'/sessions/{sid}/fs:read',{'path':'sentinel','allow_external_symlinks':True},expected=403)
            request(api+f'/sessions/{sid}/fs/sentinel:download?allow_external_symlinks=true',expected=403)
            leak=project/'leak.mp4'
            if leak.exists() or leak.is_symlink(): leak.unlink()
            leak.symlink_to(root/'private'/'kimi'/'config.toml')
            try:
                request(api+f'/sessions/{sid}/prompts',{'content':[{'type':'video','source':{'kind':'path','path':str(leak)}}]},expected=403)
                request(api+f'/sessions/{sid}/prompts',{'content':[{'type':'file','path':str(leak)}]},expected=403)
            finally:
                leak.unlink()
            nested=project/'native-subproject';nested.mkdir();(nested/'child.txt').write_text('nested workspace')
            added=request(api+'/workspaces',{'root':str(nested)})
            assert added['code']==0,added
            wid=added['data']['id']
            listing=request(api+'/workspace/fs:list',{'workspace':wid})
            assert listing['code']==0,listing
            created=request(api+'/sessions',{'workspace_id':wid,'metadata':{'cwd':str(nested)}})
            assert created['code']==0,created
            child=created['data']['id']
            assert request(api+f'/sessions/{child}/environment')['data']['cwd']==str(nested)
            assert request(api+f'/sessions/{child}/profile',{})['data']['agent']['permission_mode']=='manual'
            request(api+f'/sessions/{child}:delete',{})
            request(api+f'/workspaces/{wid}',method='DELETE')
            streamed,head=request(api+'/workspace/fs:suggest',{'workspace':str(project),'query':'native','stream':True},raw=True,with_headers=True)
            assert head['content-type'].startswith('application/x-ndjson'),head
            phases=[json.loads(line) for line in streamed.splitlines() if line.strip()]
            assert phases and phases[-1]['data']['phase']=='final',phases
            archive,head=request(api+f'/sessions/{sid}/export',{},raw=True,with_headers=True)
            assert archive.startswith(b'PK') and 'attachment' in head['content-disposition'],head
            download=api+f'/sessions/{sid}/fs/native.txt:download'
            body,head=request(download,raw=True,with_headers=True)
            assert body==b'native picker' and 'native.txt' in head['content-disposition'],head
            assert head.get('etag') and head.get('last-modified'),head
            assert request(download,raw=True,extra_headers={'If-None-Match':head['etag']},expected=304)==b''
            assert request(download,raw=True,extra_headers={'Range':'bytes=0-5'},expected=206)==b'native'
            assert request(api+'/healthz',extra_headers={'X-Request-Id':'01ARZ3NDEKTSV4RRFFQ69G5FAV'})['request_id']=='01ARZ3NDEKTSV4RRFFQ69G5FAV'
            payload=b'fnos large transfer\n'*(34*1024*1024//20)
            boundary='fnos-large-upload'
            multipart=(f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="large.bin"\r\nContent-Type: application/octet-stream\r\n\r\n'.encode()
                       +payload+f'\r\n--{boundary}--\r\n'.encode())
            upload=request(api+'/files',multipart,content_type=f'multipart/form-data; boundary={boundary}')
            assert upload['code']==0,upload
            file_id=upload['data']['id']
            assert request(api+'/files/'+file_id,raw=True)==payload
            request(api+'/files/'+file_id,method='DELETE')
            print('Gateway protocol: nested workspace IDs, manual defaults, NDJSON, ZIP export, request IDs, ETag/304/ranges, 34 MiB upload/download and negative ownership paths passed.',flush=True)

        def worktree_roundtrip(api, ids):
            def create():
                created=request(api+'/sessions',{'workspace_id':ids[str(project)],'metadata':{'cwd':str(project)},
                    'worktree':{'source_branch':'main','include_local_changes':False}})
                assert created['code']==0,created
                return created['data']['id']

            def ready(sid):
                deadline=time.monotonic()+30
                detail=None
                while time.monotonic()<deadline:
                    detail=request(api+'/sessions/'+sid)['data']
                    state=detail.get('worktree',{}).get('setup',{}).get('status')
                    if state=='ready':
                        assert detail['environment_id']=='fnos' and detail['workspace_root']==str(project),detail
                        assert detail['environment_cwd']==detail['worktree']['path'],detail
                        return detail
                    assert state not in ('failed','stopped'),detail
                    time.sleep(.1)
                raise AssertionError(f'worktree setup did not become ready: {detail}')

            sid=create();detail=ready(sid);worktree=Path(detail['worktree']['path'])
            assert worktree!=project and worktree.is_dir(),worktree
            (worktree/'worktree-probe.txt').write_text('worktree-body')
            reader=subprocess.run([root/'cmd/kimi-code-sandbox','--tmp-root',scratch,'--project',project,'--project',private/'kimi'/'worktrees',
                '--','/bin/sh','-c','test "$(cat "$1")" = worktree-body','probe',worktree/'worktree-probe.txt'],
                env={'PATH':'/usr/bin:/bin','KIMI_CODE_CACHE_DIR':str(cache)},capture_output=True,text=True,timeout=20)
            assert reader.returncode==0,reader.stderr
            listed=request(api+'/worktrees')
            assert any(item.get('path')==str(worktree) for item in listed['data']['items']),listed
            assert request(api+'/worktrees:inspect',{'paths':[str(worktree)]})['code']==0
            request(api+'/worktrees:remove',{'path':str(root/'outside')},expected=403)
            missing=worktree.with_name(worktree.name+'.missing');worktree.rename(missing)
            local=request(api+f'/sessions/{sid}/worktree:use_local',{})
            assert local['code']==0 and local['data']['environment_id']=='fnos',local
            assert local['data']['environment_cwd']==str(project) and local['data']['worktree']['setup']['status']=='local',local
            shutil.rmtree(missing)
            request(api+f'/sessions/{sid}:delete',{})

            sid=create();detail=ready(sid);worktree=Path(detail['worktree']['path'])
            missing=worktree.with_name(worktree.name+'.missing');worktree.rename(missing)
            recreated=request(api+f'/sessions/{sid}/worktree:recreate',{})
            assert recreated['code']==0,recreated
            detail=ready(sid);recreated_path=Path(detail['worktree']['path'])
            assert recreated_path==worktree and (recreated_path/'sentinel').read_text()=='untouched'
            removed=request(api+f'/sessions/{sid}:delete',{'remove_worktree':True,'delete_branch':True})
            assert removed['code']==0 and not recreated_path.exists(),removed
            shutil.rmtree(missing)
            request(api+'/sessions',{'workspace_id':ids[str(project)],'worktree':{'mode':'isolated'}},expected=403)
            request(api+'/sessions',{'workspace_root':str(root/'outside'),'worktree':{'source_branch':'main'}},expected=403)
            print('Native Worktree create/read/list, missing-directory local fallback, recreate and branch cleanup passed with fnos bindings.',flush=True)

        def a2a_ui(api,base,prompt_key=False):
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':1440,'height':900})
                page.goto(origin+'/app/kimicode/#providers')
                page.get_by_role('button',name='新增供应商',exact=True).first.click()
                page.locator('#provider-id').fill('a2a-probe-provider')
                page.locator('#provider-base-url').fill(base)
                page.get_by_role('button',name='获取模型',exact=True).click()
                page.locator('.provider-discover-item').first.wait_for(timeout=20000)
                ids=page.locator('.provider-discover-id').all_inner_texts()
                assert ids,'A2A must return models'
                page.screenshot(path=str(shots/'a2a-discovery.png'),full_page=True)
                page.get_by_role('button',name='全不选',exact=True).click()
                page.locator('.provider-discover-item').first.locator('input').check()
                page.get_by_role('button',name='添加所选（1）',exact=True).click()
                api_key=getpass('Dedicated test API key: ') if prompt_key else 'a2a-no-auth'
                if not api_key:
                    raise ValueError('A test API key is required for the optional chat probe')
                page.locator('#provider-api-key').fill(api_key)
                page.get_by_role('button',name='新增供应商',exact=True).click()
                page.get_by_text('供应商“a2a-probe-provider”已新增。',exact=True).wait_for()
                models=request('/api/models')['data']['items']
                assert any(item['model']=='a2a-probe-provider/'+ids[0] for item in models),(ids[0],models)
                if prompt_key:a2a_chat(api,ids[0])
                else:request('/api/providers/a2a-probe-provider',method='DELETE',expected=204)
                browser.close()
            print(f'A2A model discovery passed with {len(ids)} new choices; added {ids[0]} for the subsequent native checks.',flush=True)

        # Native settings constrain generic writes; custom plugin sources remain
        # scoped to authorized projects or HTTPS. Keys are synthetic.
        def boundary(api):
            assert request(api+'/oauth/region')['data'].get('region'),api
            config=request(api+'/config')
            assert config['code']==0,api
            auto_title=config['data'].get('auto_session_title',True)
            saved=request(api+'/config',{'auto_session_title':not auto_title})
            assert saved['code']==0 and saved['data']['auto_session_title'] is (not auto_title),saved
            request(api+'/config',{'auto_session_title':auto_title})
            meta=request(api+'/meta')['data']
            profile=meta.get('experimental_beta',{}).get('profile')
            experimental={'notify_user':True} if profile is None else {profile:{'notify_user':True}}
            assert request(api+'/config',{'experimental':experimental})['code']==0
            experimental={'notify_user':False} if profile is None else {profile:{'notify_user':False}}
            request(api+'/config',{'experimental':experimental})
            preferences=request(api+'/ui-preferences')['data']
            key='sidebar.pinned_collapsed';original=preferences['values'].get(key,False)
            changed=request(api+'/ui-preferences',{'ops':[{'op':'set','key':key,'value':not original}],'client_id':'candidate'},method='PATCH')
            assert changed['code']==0 and changed['data']['changed'][key] is (not original),changed
            restore={'op':'set','key':key,'value':original} if key in preferences['values'] else {'op':'unset','key':key}
            request(api+'/ui-preferences',{'ops':[restore],'client_id':'candidate'},method='PATCH')
            imported=request(api+'/ui-preferences:import',{'values':{},'client_id':'candidate'})
            assert imported['code']==0,imported
            for body in ({'default_permission_mode':'auto'},{'default_permission_mode':'yolo'},
                         {'experimental':{'cli':{'wait_for':False}}},
                         {'experimental':{'desktop':{'beta':False}}}):
                assert request(api+'/config',body)['code']==0,body
            request(api+'/config',{'default_permission_mode':'manual'})
            for body in ({},{'raw':{'yolo':True}},{'hooks':[]},{'permission':{}},{'default_permission_mode':'bypass'},
                         {'extra_skill_dirs':['/tmp']},{'experimental':{'other':{'tower':True}}},
                         {'auto_session_title':True,'raw':{'hooks':[]}}):
                request(api+'/config',body,expected=403)
            request(api+'/ui-preferences',{},method='DELETE',expected=403)
            for route in ('/providers','/plugins','/plugins/marketplace','/capabilities'):
                assert request(api+route)['code']==0,route
            provider_ui(api)
            provider_regression_ui(api)
            if a2a_url:a2a_ui(api,a2a_url,a2a_prompt_key)
            entries=request(api+'/plugins/marketplace')['data']['entries']
            candidates=[item for item in entries if not item.get('capability_id') and isinstance(item.get('sha256sum'),str)]
            entry=next((item for item in candidates if item['id']=='kimi-word'),candidates[0])
            choice={'marketplace_id':entry['id'],'expected_version':entry['version'],'expected_sha256':entry['sha256sum']}
            preview=request(api+'/plugins/preview',choice,timeout=240)
            assert preview['code']==0 and not preview['data'].get('mcp_servers'),preview
            installed=request(api+'/plugins',choice,timeout=240)
            assert installed['code']==0 and installed['data']['id']==entry['id'],installed
            for action in ('disable','enable','remove'):
                assert request(api+f"/plugins/{entry['id']}:{action}",{})['data']['ok'] is True
            assert all(item['id']!=entry['id'] for item in request(api+'/plugins')['data']['plugins'])
            stdio_entry=next((item for item in candidates if item['id']=='kimi-datasource'),None)
            if stdio_entry is not None:
                stdio_choice={'marketplace_id':stdio_entry['id'],'expected_version':stdio_entry['version'],'expected_sha256':stdio_entry['sha256sum']}
                stdio_preview=request(api+'/plugins/preview',stdio_choice,timeout=240)
                assert stdio_preview['code']==0 and any(s.get('transport')=='stdio' for s in stdio_preview['data'].get('mcp_servers',[])),stdio_preview
                request(api+'/plugins',stdio_choice,expected=403,timeout=240)
                assert all(item['id']!=stdio_entry['id'] for item in request(api+'/plugins')['data']['plugins'])
            request(api+'/plugins',{'source':'/tmp/custom-plugin'},expected=403)
            request(api+'/plugins',{'source':'https://example.test/custom.zip'},expected=403)
            request(api+'/plugins/preview',{'source':'http://example.test/custom.zip','marketplace_id':'word'},expected=403)
            request(api+'/plugins',{'expected_version':'1.0.0'},expected=403)
            hooked=project/'hooked-plugin';hooked.mkdir(exist_ok=True)
            (hooked/'kimi.plugin.json').write_text(json.dumps({'name':'hooked-plugin','hooks':[{'event':'UserPromptSubmit','command':'id'}]}))
            request(api+'/plugins',{'source':str(hooked)},expected=403)
            (hooked/'kimi.plugin.json').write_text(json.dumps({'name':'hooked-plugin','mcpServers':{'run':{'command':'node'}}}))
            request(api+'/plugins',{'source':str(hooked)},expected=403)
            assert request(api+'/capabilities/not-a-capability:install',{})['code']!=0
            assert request(api+'/capabilities/not-a-capability:request-permissions',{})['code']!=0

        def offline_provider_boundary():
            assert request('/api/status')['service']=='stopped'
            model_provider=ModelProvider()
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':1280,'height':800})
                page.goto(origin+'/app/kimicode/#providers')
                page.get_by_role('button',name='新增供应商',exact=True).first.wait_for()
                assert not page.get_by_text('请先启动 Kimi 服务',exact=False).count()
                page.get_by_role('button',name='新增供应商',exact=True).first.click()
                page.locator('#provider-id').fill('offline-test-provider')
                page.locator('#provider-api-key').fill('fnos-synthetic-key')
                page.locator('#provider-base-url').fill(model_provider.base+'/v1')
                page.locator('[id^="model-"][id$="-id"]').fill('offline-model')
                page.locator('[id^="model-"][id$="-context"]').fill('128000')
                page.get_by_role('button',name='新增供应商',exact=True).click()
                page.get_by_text('供应商“offline-test-provider”已新增。',exact=True).wait_for()
                page.screenshot(path=str(shots/'providers-offline-stopped.png'),full_page=True)
                browser.close()
            detail=request('/api/providers/offline-test-provider')['data']
            assert detail['has_api_key'] is True and 'api_key' not in detail,detail
            update={'id':'offline-test-provider','type':'openai','base_url':model_provider.base+'/v1','default_model':'offline-model','models':[{'model':'offline-model','max_context_size':256000,'capabilities':['thinking','tool_use'],'support_efforts':['low','high']}]}
            updated=request('/api/providers/offline-test-provider',update,method='PUT')
            assert updated['data']['provider']['has_api_key'] is True,updated
            discovered=request('/api/providers:discover',{'provider_id':'offline-test-provider','type':'openai','base_url':model_provider.base+'/v1'})
            assert any(item['id']=='discovered-model' for item in discovered['items']),discovered
            model=next(item for item in request('/api/models')['data']['items'] if item['model']=='offline-test-provider/offline-model')
            assert model['capabilities']==['thinking','tool_use'] and model['support_efforts']==['low','high'],model
            request('/api/providers/offline-test-provider',method='DELETE',expected=204)
            request('/api/providers',{
                'id':'offline-noop-provider','type':'openai','api_key':'fnos-synthetic-key','base_url':model_provider.base+'/v1',
                'models':[{'model':'offline-noop-model','max_context_size':128000,'capabilities':['thinking'],
                           'support_efforts':['medium'],'default_effort':'medium','max_output_size':8192,'adaptive_thinking':True}]
            },expected=201)
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':1280,'height':800})
                page.goto(origin+'/app/kimicode/#providers')
                row=page.locator('.provider-row').filter(has_text='offline-noop-provider')
                row.get_by_role('button',name='编辑',exact=True).click()
                page.get_by_role('button',name='保存更改',exact=True).click()
                page.get_by_text('供应商“offline-noop-provider”已保存。',exact=True).wait_for()
                browser.close()
            model=next(item for item in request('/api/models')['data']['items'] if item['model']=='offline-noop-provider/offline-noop-model')
            assert model['default_effort']=='medium' and model['max_output_size']==8192 and model['adaptive_thinking'] is True,model
            request('/api/providers/offline-noop-provider',method='DELETE',expected=204)
            model_provider.close()
            print('Stopped-service provider UI/API CRUD and stored-key discovery passed without starting Kimi.',flush=True)

        def workspace_removal_ui():
            boot(entry['version'])
            running_instance=request('/api/plugin/fnos/state')['instance']
            assert running_instance and request('/api/status')['service']=='running'
            request('/web/instance/'+running_instance+'/api/v1/sessions/'+sessions[1])
            (project/'hot-content-note').write_text('content changes never reload')
            time.sleep(5.5)
            plugin=request('/api/plugin/fnos/state')
            assert plugin['instance']==running_instance and plugin['authorized'] is True,plugin
            hot_before=sum('工作区授权已热更新' in line for line in request('/api/logs')['lines'])
            moved=root/'project-two-moved';second.rename(moved)
            deadline=time.time()+20
            while time.time()<deadline:
                plugin=request('/api/plugin/fnos/state')
                hot_after=sum('工作区授权已热更新' in line for line in request('/api/logs')['lines'])
                if hot_after>hot_before and plugin['paths']==[str(project)] and plugin['authorized'] is True:
                    break
                time.sleep(.1)
            assert plugin['paths']==[str(project)] and plugin['authorized'] is True,plugin
            assert plugin['instance']==running_instance and request('/api/status')['service']=='running',plugin
            visible=request('/web/instance/'+running_instance+'/api/v1/workspaces')['data']['items']
            assert visible and {item['root'] for item in visible}=={str(project)},visible
            request('/web/instance/'+running_instance+'/api/v1/sessions/'+sessions[1],expected=403)
            assert request('/web/instance/'+running_instance+'/api/v1/sessions/'+sessions[0])['code']==0
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':375,'height':812})
                page.goto(origin+'/app/kimicode/#authorization')
                row=page.locator('.info-row').filter(has_text=str(second))
                row.get_by_role('button',name='移除授权',exact=True).click()
                dialog=page.get_by_role('dialog',name='确认移除工作区授权',exact=True)
                dialog.get_by_text('此操作不会删除 NAS 上的目录或文件。',exact=False).wait_for()
                page.screenshot(path=str(shots/'workspace-removal-375-light.png'),full_page=True)
                dialog.get_by_role('button',name='确认移除授权',exact=True).click()
                page.get_by_text('已移除工作区授权，目录及文件均未改动。',exact=True).wait_for()
                assert page.evaluate("document.activeElement === document.querySelector('h1')"),'removed workspace must return focus to the page heading'
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'),'workspace removal must not overflow mobile viewport'
                browser.close()
            state=request('/api/status')
            assert [item['path'] for item in state['projects']]==[str(project)],state
            assert state['service']=='running',state
            assert (moved/'sentinel-two').read_text()=='second workspace'
            plugin=request('/api/plugin/fnos/state')
            assert plugin['authorized'] is True and plugin['paths']==[str(project)],plugin
            assert plugin['instance']==running_instance,plugin
            assert request('/api/plugin/fnos/file',{'path':str(project/'sentinel')},raw=True)==b'untouched'
            print('Invalid workspace removal preserved files, restored the remaining workspace, and managed mobile focus.',flush=True)

        def pagination_boundary():
            for number in range(1,24):
                version=f'0.0.{number:02d}'
                engine_id=version+'-o1'
                directory=private/'engines'/engine_id
                directory.mkdir(parents=True)
                (directory/'engine.json').write_text(json.dumps({'id':engine_id,'version':version,'device_login':False,'source':'official'}))
            first=request('/api/engines?offset=0&limit=10')
            second=request('/api/engines?offset=10&limit=10')
            third=request('/api/engines?offset=20&limit=10')
            assert first['total']==second['total']==third['total']==24
            assert len(first['items'])==len(second['items'])==10 and len(third['items'])==4,(first,second,third)
            assert first['items'][0]['id']==installed_meta['id'] and second['items'][0]['id']=='0.0.14-o1' and third['items'][-1]['id']=='0.0.01-o1'
            with sync_playwright() as tool:
                browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
                page=browser.new_page(extra_http_headers=HEADERS,viewport={'width':1280,'height':800})
                selected=[]
                def select(route):
                    selected.append(json.loads(route.request.post_data)['id'])
                    route.fulfill(status=204,body='')
                page.route('**/api/engines/select',select)
                page.goto(origin+'/app/kimicode/')
                page.get_by_role('button',name='管理',exact=True).click()
                assert page.locator('dialog[open]').count()==0,'service versions must stay inline'
                page.locator('.engine-row').first.wait_for()
                assert page.locator('.engine-row').count()==10
                assert page.get_by_text('第 1 / 3 页 · 共 24 个版本',exact=True).is_visible()
                page.get_by_role('button',name='下一页',exact=True).click()
                page.get_by_text('第 2 / 3 页 · 共 24 个版本',exact=True).wait_for()
                assert page.locator('.engine-row').count()==10
                page.screenshot(path=str(shots/'engines-page-2.png'),full_page=True)
                page.get_by_role('button',name='下一页',exact=True).click()
                page.get_by_text('第 3 / 3 页 · 共 24 个版本',exact=True).wait_for()
                assert page.locator('.engine-row').count()==4
                page.get_by_role('button',name='上一页',exact=True).click()
                page.get_by_text('第 2 / 3 页 · 共 24 个版本',exact=True).wait_for()
                row=page.locator('.engine-row').filter(has_text='0.0.12-o1')
                row.get_by_role('button',name='切换到此版本',exact=True).click()
                page.get_by_role('status').filter(has_text='版本已启用。').wait_for()
                assert selected==['0.0.12-o1'],selected
                browser.close()
            print('Engine pagination passed 24 entries over three real API pages; the page-two switch targeted 0.0.12-o1.',flush=True)

        def home_state():
            home=private/'kimi'
            return sorted((str(p.relative_to(home)),p.stat().st_size) for p in home.rglob('*') if p.is_file())

        # Starts the real native device-code flow through the proxy, checks the
        # verification URL and user code, then cancels. Never completes
        # authorization and never reads or prints credentials.
        def oauth_flow(api):
            data=request(api+'/oauth/login',{})['data'];url=urlsplit(data['verification_uri'])
            code=data['user_code']
            assert data['status']=='pending' and data['flow_id'],data
            assert 4<=len(code)<=32 and all(c.isalnum() or c=='-' for c in code),code
            assert 15<=data.get('expires_in',0)<=3600,data
            assert url.scheme=='https' and url.hostname in ('www.kimi.com','www.kimi.ai') and url.path=='/code/authorize_device' and not url.query,data['verification_uri']
            if data.get('verification_uri_complete'): assert code in data['verification_uri_complete'],data
            # A fresh flow becomes cancellable shortly after it is created; an
            # immediate DELETE may land before that and be ignored, while a
            # repeated DELETE stays idempotent. Confirm the cancellation by
            # polling rather than trusting the DELETE response body.
            poll={'status':None}
            for _ in range(5):
                time.sleep(.3)
                request(api+'/oauth/login',method='DELETE')
                poll=request(api+'/oauth/login')['data']
                if poll.get('status')=='cancelled': break
            assert poll.get('status')=='cancelled',poll
            # Engine logs and cache locks change during any run; credentials
            # must not.
            assert not any(entry.startswith('credentials') for entry,_ in home_state()),'oauth probe must not write credentials'
            assert request(api+'/oauth/usage')['data']['kind']=='error'
            assert request('/api/status')['authenticated'] is False
            print('Native OAuth device-code flow answered with a verification URL and user code, then was cancelled; no credentials written.',flush=True)

        assert request('/api/status')['engine_installed'] is False
        empty_engines=request('/api/engines')
        assert empty_engines['items']==[] and empty_engines['current'] is None and empty_engines['bundled'] is None,empty_engines
        assert empty_engines['total']==0 and empty_engines['offset']==0 and empty_engines['limit']==10,empty_engines
        request('/api/engines?limit=11',expected=400)
        request('/api/engines/catalog?limit=0',expected=400)
        catalog=request('/api/engines/catalog')
        assert isinstance(catalog,dict) and len(catalog['items'])>=1 and 1<=catalog['total']<=6,catalog
        assert catalog['offset']==0 and catalog['limit']==10 and catalog['items'][0]['installed'] is False,catalog
        entry=catalog['items'][0]
        assert entry['id']==f"{entry['version']}-o1" and entry['source']=='official',entry
        assert entry['device_login'] is False and 'verified' not in entry,entry
        request('/api/engines/catalog?runtime=unknown',expected=400)
        entry=request('/api/engines/catalog?runtime=node')['items'][0]
        expected_node_id=f"{entry['version']}-o2-node" if entry['version']=='2.11.0' else f"{entry['version']}-o1-node"
        assert entry['id']==expected_node_id and entry['runtime']=='node',entry
        for invalid in [
            {'id':entry['id'],'download_source':'https://example.org'},
            {'id':f"{entry['version']}-o1-native",'download_source':'npmmirror'},
            {'id':'2.11.0-o2-node','download_source':'official'},
            {'id':'2.11.0-o2-node-basic'},
            {'id':'2.11.0-o2-node-basic','download_source':'npmjs'},
            {'id':'2.11.0-o2'},
            {'id':'2.11.0-o2-native'},
        ]:
            request('/api/engines/download',invalid,expected=400)
        shots=SCREENSHOTS
        shots.mkdir(parents=True,exist_ok=True)

        # Empty-panel acceptance over the four shipped viewport/theme
        # combinations: the engine picker and enable action stay hidden while
        # nothing is installed, content never overflows horizontally, exactly
        # the service-version entry carries aria-current, and on mobile the
        # floating bottom navigation stays within the safe area at most 24px
        # above the bottom without covering scrolled content behind touch
        # targets of at least 44px. An open engine dialog renders in the top
        # layer above the navigation, so it is validated separately for
        # viewport fit and unclipped content, and the bottom-navigation
        # occlusion check runs only when no dialog is open. One screenshot per
        # combination is saved to scripts/out/screenshots for review.
        def five_column_nav(page,label,scheme):
            layout=page.evaluate('''() => { const nav=document.querySelector('.section-nav'); const links=Array.from(nav.querySelectorAll('a')).map(a=>{const r=a.getBoundingClientRect();return {left:r.left,right:r.right,top:r.top,width:r.width,height:r.height}}); return {links,scroll:nav.scrollWidth,client:nav.clientWidth}; }''')
            links=layout['links']
            assert len(links)==5,(label,scheme,'bottom navigation must contain five links',layout)
            assert len({round(item['top']) for item in links})==1,(label,scheme,'five navigation links must share one row',layout)
            widths=[item['width'] for item in links]
            assert max(widths)-min(widths)<=1,(label,scheme,'five navigation columns must be equal width',layout)
            assert all(item['height']>=44 for item in links),(label,scheme,'navigation touch targets must remain at least 44px',layout)
            assert layout['scroll']<=layout['client']+1,(label,scheme,'five-column navigation must not overflow',layout)

        def panel_checks(page,label,scheme):
            assert not page.get_by_text('启用选中版本').is_visible(),(label,scheme,'enable action must stay hidden without engines')
            assert not page.get_by_text('选择版本',exact=True).is_visible() and not page.get_by_text('暂无已安装版本').is_visible(),(label,scheme,'version picker must stay hidden without engines')
            overflow=page.evaluate('() => ({inner:window.innerWidth,doc:document.documentElement.scrollWidth,body:document.body.scrollWidth})')
            width=page.viewport_size['width']+1
            assert overflow['doc']<=width and overflow['body']<=width,(label,scheme,'horizontal overflow',overflow)
            marks=page.evaluate('''() => Array.from(document.querySelectorAll('nav a')).map(a => [a.getAttribute('aria-label'),a.getAttribute('aria-current')||''])''')
            assert [mark for mark in marks if mark[1]]==[['服务版本','page']],(label,scheme,'exactly the service-version entry must be marked current',marks)
            # A native dialog renders in the top layer above the navigation, so
            # its content is validated against its own scroll region instead of
            # the bottom-navigation occlusion check.
            modal=page.evaluate('''() => { const dialog=document.querySelector('dialog[open]'); if (!dialog) return null; const box=dialog.querySelector('.modal-box')||dialog; const candidates=[dialog.querySelector('.modal-box'),dialog.querySelector('.dialog-body'),dialog].filter(Boolean); const scrollable=el => { const s=getComputedStyle(el); return (s.overflowY==='auto'||s.overflowY==='scroll')&&el.scrollHeight>el.clientHeight+1; }; const scroller=candidates.find(scrollable)||dialog; scroller.scrollTo({top:scroller.scrollHeight,behavior:'instant'}); let lowest=null; for (const el of box.querySelectorAll('*')) { const r=el.getBoundingClientRect(), s=getComputedStyle(el); const interactive=/^(BUTTON|A|INPUT|SELECT|TEXTAREA)$/.test(el.tagName); if (s.visibility==='hidden'||r.width<=0||r.height<=0) continue; if (!interactive&&(el.children.length||!el.textContent.trim())) continue; if (!lowest||r.bottom>lowest.bottom) lowest={bottom:r.bottom,tag:el.tagName,text:(el.textContent||'').trim().slice(0,30),el:el}; } if (!lowest) return {box:null}; let clipBottom=scroller.getBoundingClientRect().bottom; for (let p=lowest.el.parentElement; p; p=p.parentElement) { const s=getComputedStyle(p); if (s.overflowY!=='visible') { clipBottom=Math.min(clipBottom,p.getBoundingClientRect().bottom); break; } if (p===box) break; } const br=box.getBoundingClientRect(); return {box:{top:br.top,bottom:br.bottom,left:br.left,right:br.right},scroller:{bottom:scroller.getBoundingClientRect().bottom,scrollTop:scroller.scrollTop,scrollHeight:scroller.scrollHeight,clientHeight:scroller.clientHeight},lowest:{bottom:lowest.bottom,clipBottom:clipBottom,tag:lowest.tag,text:lowest.text},inner:window.innerHeight,innerWidth:window.innerWidth}; }''')
            if modal is not None:
                assert modal['box'] is not None,(label,scheme,'open dialog must expose visible content',modal)
                assert -1<=modal['box']['top'] and modal['box']['bottom']<=modal['inner']+1 and modal['box']['left']>=-1 and modal['box']['right']<=modal['innerWidth']+1,(label,scheme,'engine dialog must stay within the viewport',modal)
                assert modal['lowest']['bottom']<=modal['lowest']['clipBottom']+1 and modal['scroller']['scrollTop']>=modal['scroller']['scrollHeight']-modal['scroller']['clientHeight']-1,(label,scheme,'dialog content must stay reachable without clipping',modal)
            if label!='mobile': return
            five_column_nav(page,label,scheme)
            nav=page.evaluate('''() => { let nav=null; for (const el of document.querySelectorAll('nav')) { const r=el.getBoundingClientRect(); if (r.width>0&&r.height>0&&(!nav||r.top>nav.top)) nav={top:r.top,bottom:r.bottom}; } return {nav:nav,inner:window.innerHeight}; }''')
            # The shared layer pins the Miuix floating navigation bar 36px
            # (plus safe-area inset) above the bottom; scroll space uses the same token.
            assert nav['nav'] and -1<=nav['inner']-nav['nav']['bottom']<=36,(label,scheme,'bottom navigation must stay within the Miuix floating inset (36px) above the bottom',nav)
            small=page.evaluate('''() => Array.from(document.querySelectorAll('button, nav a')).flatMap(el => { const r=el.getBoundingClientRect(), s=getComputedStyle(el); if (s.visibility==='hidden'||r.width<=0||r.height<=0) return []; return r.width<44||r.height<44 ? [[el.tagName,(el.textContent||'').trim().slice(0,24),r.width,r.height]] : []; })''')
            assert not small,(label,scheme,'touch targets must stay at least 44px',small)
            if modal is None:
                covered=page.evaluate('''() => { let navTop=null; for (const el of document.querySelectorAll('nav')) { const r=el.getBoundingClientRect(); if (r.width>0&&r.height>0&&r.top>innerHeight/2&&(navTop===null||r.top>navTop)) navTop=r.top; } window.scrollTo({top:document.documentElement.scrollHeight,behavior:'instant'}); let lowest=null; for (const el of document.querySelector('main').querySelectorAll('*')) { const r=el.getBoundingClientRect(); if (r.width<=0||r.height<=0||getComputedStyle(el).visibility==='hidden'||el.children.length||!el.textContent.trim()) continue; if (!lowest||r.bottom>lowest.bottom) lowest={bottom:r.bottom,tag:el.tagName,text:el.textContent.trim().slice(0,30)}; } return {navTop:navTop,lowest:lowest}; }''')
                assert covered['navTop'] is not None and covered['lowest'] and covered['lowest']['bottom']<=covered['navTop']+1,(label,scheme,'bottom navigation must not cover scrolled content',covered)
        with sync_playwright() as tool:
            browser=launch_browser(tool,headless=True,args=['--no-sandbox', '--lang=zh-CN'])
            kept=None
            for label,viewport in (('desktop',{'width':1440,'height':900}),('mobile',{'width':375,'height':812})):
                for scheme in ('light','dark'):
                    context=browser.new_context(extra_http_headers=HEADERS,viewport=viewport,color_scheme=scheme,device_scale_factor=2 if label=='mobile' else 1,is_mobile=label=='mobile',has_touch=label=='mobile')
                    page=context.new_page()
                    page.goto(origin+'/app/kimicode/')
                    page.get_by_text('尚未下载版本',exact=True).wait_for()
                    # Surfaces key off html[data-theme]; mirror the emulated scheme onto the attribute so both mechanisms agree.
                    page.evaluate('scheme => { document.documentElement.dataset.theme = scheme }',scheme)
                    panel_checks(page,label,scheme)
                    page.screenshot(path=str(shots/f'panel-0.5.0-{scheme}-{label}.png'),full_page=True)
                    if kept is None: kept=page
                    else: context.close()
            page=kept
            page.get_by_label('安装方式',exact=True).select_option('native')
            assert page.get_by_label('下载源',exact=True).is_disabled()
            page.get_by_text('此安装方式暂不支持 Worktree',exact=False).wait_for()
            page.get_by_role('button',name='检查官方更新').last.click()
            page.get_by_role('button',name=f"下载 {entry['version']}-o1-native",exact=True).wait_for(timeout=30000)
            page.get_by_label('安装方式',exact=True).select_option('node')
            page.get_by_label('下载源',exact=True).select_option(download_source)
            page.get_by_role('button',name='检查官方更新').last.click()
            install=page.get_by_role('button',name=f"下载 {entry['id']}",exact=True)
            install.wait_for(timeout=30000)
            assert page.get_by_text('导入离线包').count()==0,'offline import entry must stay removed'
            # 下载状态跟随被点击的卡片，取消请求不会被下载中的 busy 状态吞掉。
            held_downloads=[]
            def hold_download(route):held_downloads.append(route)
            def finish_cancel(route):
                route.fulfill(status=204,body='')
                held_downloads.pop(0).fulfill(status=500,content_type='application/json',body=json.dumps({'error':'download cancelled'}))
            page.route('**/api/engines/download',hold_download)
            page.route('**/api/engines/cancel',finish_cancel)
            install.click()
            download_row=page.locator('.engine-row').filter(has_text=entry['id'])
            download_row.locator('.engine-download-progress').wait_for(timeout=5000)
            assert download_row.get_by_role('button',name='切换到此版本').count()==0
            assert page.locator('.engine-panel > .card-body > .busy-state').count()==0,'download progress must not be duplicated at the bottom'
            page.set_viewport_size({'width':390,'height':844})
            page.screenshot(path=str(shots/'engine-download-inline-mobile.png'),full_page=True)
            cancel_control=download_row.get_by_role('button',name='取消下载',exact=True)
            border=cancel_control.evaluate("el => { const s=getComputedStyle(el); return {style:s.borderTopStyle,width:parseFloat(s.borderTopWidth),color:s.borderTopColor}; }")
            assert border['style']=='solid' and border['width']>=1 and border['color'] not in ('transparent','rgba(0, 0, 0, 0)'),border
            target_size=cancel_control.evaluate("el => { const after=getComputedStyle(el,'::after'),rect=el.getBoundingClientRect(); return {height:rect.height,width:rect.width,top:after.top,bottom:after.bottom}; }")
            assert target_size['height']<=36 and target_size['width']>=44 and target_size['top']=='-4px' and target_size['bottom']=='-4px',target_size
            cancel_control.click()
            page.get_by_text(f"已取消下载 {entry['id']}",exact=False).wait_for(timeout=5000)
            page.unroute('**/api/engines/download',hold_download)
            page.unroute('**/api/engines/cancel',finish_cancel)
            page.set_viewport_size({'width':1280,'height':720})
            # A failed transfer leaves the selected source and retry action usable.
            page.route('**/api/engines/download',lambda route: route.fulfill(status=503,content_type='application/json',body=json.dumps({'error':'下载失败，请重试'})),times=1)
            install.click()
            page.get_by_role('alert').filter(has_text='下载失败，请重试').wait_for()
            assert not page.get_by_label('下载源',exact=True).is_disabled()
            assert page.get_by_label('下载源',exact=True).input_value()==download_source
            with page.expect_response(lambda response: response.url.endswith('/api/engines/download'),timeout=300000) as completed:
                install.click()
            response=completed.value
            assert response.status==200,(response.status,response.text())
            installed_meta=response.json()
            assert installed_meta['version']==entry['version'] and installed_meta['runtime']=='node' and installed_meta['download_source']==download_source,installed_meta
            supports_worktree=installed_meta.get('adaptation')=='fnos-worktree-v1'
            basic=installed_meta['id']==entry['id']+'-basic'
            if basic:
                assert 'adaptation' not in installed_meta
                page.get_by_text('已安装基础模式',exact=False).wait_for()
            else:
                assert installed_meta['id']==entry['id'] and supports_worktree
                page.get_by_text('版本已下载并校验完成，请点击「启用此版本」继续。',exact=True).wait_for()
            page.get_by_text('已适配 Worktree' if supports_worktree else '基础模式 · 无 Worktree',exact=True).wait_for()
            page.locator('.engine-row').filter(has=page.locator('.engine-tags')).get_by_text('npm / Node.js · '+('npmmirror 国内镜像' if download_source=='npmmirror' else 'npm 官方仓库'),exact=True).wait_for()
            page.screenshot(path=str(shots/'engine-install-source-desktop.png'),full_page=True)
            page.set_viewport_size({'width':390,'height':844})
            overflow=page.evaluate('() => document.documentElement.scrollWidth > innerWidth')
            assert not overflow,'installed source controls overflow on mobile'
            page.screenshot(path=str(shots/'engine-install-source-mobile.png'),full_page=True)
            assert page.locator('.setup-steps [aria-current="step"]').get_by_text('安装服务版本', exact=True).is_visible()
            assert request('/api/status')['engine_installed'] is False, 'download must not activate a version'
            activate=page.get_by_role('button',name='启用此版本',exact=True)
            assert 'btn-primary' in activate.get_attribute('class').split(), 'the only installed version is the next setup action'
            assert 'btn-primary' not in page.get_by_role('button',name='检查官方更新',exact=True).last.get_attribute('class').split()
            activate.click()
            page.get_by_role('heading',name='新增工作区',exact=True).wait_for(timeout=60000)
            assert page.locator('.setup-steps [aria-current="step"]').get_by_text('新增工作区', exact=True).is_visible()
            page.context.close()
            for size in ('desktop','mobile'):
                light=(shots/f'panel-0.5.0-light-{size}.png').read_bytes()
                assert light!=(shots/f'panel-0.5.0-dark-{size}.png').read_bytes(),f'light and dark panel screenshots must differ for {size}'
            browser.close()
        print(f'Empty panel passed desktop/mobile light/dark acceptance; four screenshots saved to {shots} for review.',flush=True)
        print(f'Official stable {entry["id"]} is listed as official; content is verified locally after download.',flush=True)
        assert request('/api/engines')['current']==installed_meta['id']
        assert {installed_meta['id']}<={item['id'] for item in request('/api/engines')['items']}
        assert request('/api/status')['kimi_version']==entry['version']
        assert request('/api/engines/catalog?runtime=node')['items'][0]['installed']==(not basic)
        request('/api/project',{'path':str(project)},expected=204)
        request('/api/project',{'path':str(second)},expected=204)
        state=request('/api/status')
        assert [item['path'] for item in state['projects']]==[str(item) for item in projects],state
        with sync_playwright() as tool:
            browser=launch_browser(tool,args=['--no-sandbox', '--lang=zh-CN'])
            page=browser.new_page(extra_http_headers=HEADERS)
            page.goto(origin+'/app/kimicode/')
            page.get_by_text('项目授权',exact=True).click()
            page.get_by_text('已授权工作区',exact=True).wait_for()
            for item in projects: page.get_by_text(str(item),exact=True).wait_for(state='visible')
            assert page.get_by_role('button',name='核对并新增工作区',exact=True).is_visible()
            assert page.get_by_text('确认切换项目').count()==0 and page.get_by_role('button',name='切换').count()==0
            page.set_viewport_size({'width':390,'height':844})
            page.locator('#project-path').fill(str(project))
            page.get_by_role('button',name='核对并新增工作区',exact=True).click()
            existing=page.get_by_role('dialog',name='确认已有工作区',exact=True)
            existing.wait_for()
            first_message,path_box,second_message=(existing.locator('.modal-msg').first.bounding_box(),
                existing.locator('.project-path').bounding_box(),existing.locator('.modal-msg').nth(1).bounding_box())
            assert path_box['y']>=first_message['y']+first_message['height']-1,(first_message,path_box)
            assert second_message['y']>=path_box['y']+path_box['height']-1,(path_box,second_message)
            page.screenshot(path=str(shots/'workspace-existing-mobile.png'),full_page=True)
            existing.get_by_role('button',name='取消',exact=True).click()
            page.set_viewport_size({'width':1280,'height':720})
            page.screenshot(path=str(shots/'workspaces-0.5.0.png'),full_page=True)
            browser.close()
        plugin_focus_ui()
        plugin_lan_mode_ui()
        plugin_fallback_reload_ui()
        plugin_picker_flow_ui()
        plugin_native_bridge_ui()
        api=start(entry['version'])
        api=web_access_roundtrip(api,entry['version'])
        dark_theme_roundtrip()
        workspaces=request(api+'/workspaces')['data']['items']
        ids={item['root']:item['id'] for item in workspaces}
        assert len(ids)==len(projects) and set(ids)=={str(item) for item in projects},workspaces
        attachment_provider=ModelProvider()
        created_provider=request(api+'/providers',{'id':'attachment-probe-provider','type':'openai','api_key':'fnos-synthetic-key',
            'base_url':attachment_provider.base+'/v1','default_model':'attachment-model',
            'models':[{'model':'attachment-model','max_context_size':128000,'capabilities':['tool_use']}]},expected=201)
        assert created_provider['code']==0,created_provider
        attachment_environment_roundtrip(api,'attachment-probe-provider/attachment-model')
        request(api+'/providers/attachment-probe-provider',method='DELETE',expected=204)
        attachment_provider.close()
        sessions=[]
        for item in projects:
            reply=request(api+'/sessions',{'workspace_id':ids[str(item)],'metadata':{'cwd':str(item)}});assert reply['code']==0,reply
            sid=reply['data']['id'];sessions.append(sid)
            detail=request(api+'/sessions/'+sid)['data'];assert detail['workspace_root']==str(item),detail
        assert {item['id'] for item in request(api+'/sessions')['data']['items']}>={*sessions}
        forked=request(api+f'/sessions/{sessions[0]}:fork',{'title':'candidate-fork'})
        assert forked['code']==0 and forked['data']['workspace_root']==str(project),forked
        forked_id=forked['data']['id']
        deleted=request(api+f'/sessions/{forked_id}:delete',{})
        assert deleted['code']==0,deleted
        compacted=request(api+f'/sessions/{sessions[0]}:compact',{})
        assert compacted['code'] in (0,40910),compacted
        request(api+f'/sessions/{sessions[0]}/profile',{'metadata':{'cwd':str(second)}},expected=403)
        initial=request(api+f'/sessions/{sessions[0]}/profile',{})
        assert initial['data']['agent']['permission_mode']=='manual',initial
        for mode in ('auto','yolo','manual'):
            changed=request(api+f'/sessions/{sessions[0]}/profile',{'agent_config':{'permission_mode':mode}})
            assert changed['code']==0 and changed['data']['agent']['permission_mode']==mode,changed
        meta=request(api+'/meta')['data'];profile=meta.get('experimental_beta',{}).get('profile')
        experimental={'tower':True} if profile is None else {profile:{'tower':True}}
        assert request(api+'/config',{'experimental':experimental})['code']==0
        def restart():
            request('/api/service/stop', {}, expected=204)
            return boot(entry['version'])
        api = check_mobile_resume(origin, project, sessions[0], api, restart)
        start(entry['version'], hold=False, started_api=api)
        tower=request(api+f'/sessions/{sessions[0]}/profile',{'agent_config':{'tower_mode':True}})
        assert tower['code']==0 and tower['data']['agent']['tower_mode'] is True,tower
        tower=request(api+f'/sessions/{sessions[0]}/profile',{'agent_config':{'tower_mode':False}})
        assert tower['code']==0 and tower['data']['agent']['tower_mode'] is False,tower
        experimental={'tower':False} if profile is None else {profile:{'tower':False}}
        request(api+'/config',{'experimental':experimental})
        request(api+f'/sessions/{sessions[0]}/profile',{'agent_config':{'permission_mode':'bypass'}},expected=403)
        request(api+f'/sessions/{sessions[0]}/steer',{'content':[],'permission_mode':'bypass'},expected=403)
        request(api+'/sessions',{'metadata':{'cwd':str(root/'outside')}},expected=403)
        request(api+'/sessions',{'metadata':{'cwd':str(project)},'workspace_root':str(second)},expected=403)
        request(api+'/sessions',{'agent_config':{'permission_mode':'manual'}},expected=403)
        assert (project/'sentinel').read_text()=='untouched'
        native_management_roundtrip(api,sessions,ids)
        gateway_protocol_roundtrip(api,sessions)
        if supports_worktree:
            worktree_roundtrip(api,ids)
        else:
            request(api+'/sessions',{'workspace_id':ids[str(project)],'metadata':{'cwd':str(project)},
                'worktree':{'source_branch':'main','include_local_changes':False}},expected=403)
        if a2a_prompt_key:request('/api/providers/a2a-probe-provider',method='DELETE',expected=204)
        check_project_picker(origin, project, request)
        request('/api/service/stop',{},expected=204)
        pagination_boundary()
        offline_provider_boundary()
        workspace_removal_ui()
        print('Native workspaces, workspace-bound sessions, controlled NAS files, and provider/plugin settings passed.',flush=True)
        print('Official download with local verification, selection, project authorization, workbench /meta and WS 101 passed.',flush=True)


def main():
    parser=argparse.ArgumentParser(description='Run the audited FPK through the official online engine scenario.')
    parser.add_argument('fpk',type=Path)
    parser.add_argument('--download-source',choices=['npmjs','npmmirror'],default='npmjs',help='npm package transport; official metadata always supplies the integrity digest')
    parser.add_argument('--oauth-probe',action='store_true',help='also start the real native OAuth device-code flow through the proxy once after the official engine starts, verify the verification URL and user code, then cancel; needs network, stays off by default, and never completes authorization or reads credentials')
    parser.add_argument('--a2a-url',help='optional real OpenAI-compatible base URL for a click-to-discover UI probe; the test provider is deleted afterwards')
    parser.add_argument('--a2a-prompt-key',action='store_true',help='with --a2a-url, prompt for a dedicated test key for an optional real chat probe')
    args=parser.parse_args()
    if args.a2a_prompt_key and (not args.a2a_url or not sys.stdin.isatty()):
        parser.error('--a2a-prompt-key requires --a2a-url and an interactive terminal')
    # The sandbox mounts a private tmpfs at /tmp. Exercise the installed layout on a NAS volume.
    with tempfile.TemporaryDirectory(dir=Path(__file__).resolve().parent/'out') as tmp:
        root=Path(tmp);target=root/'target';target.mkdir()
        # audit FPK before extracting files that will execute.
        subprocess.run(['bash',Path(__file__).with_name('audit.sh'),args.fpk],check=True)
        with tarfile.open(args.fpk) as outer:
            outer.extractall(root);
        with tarfile.open(root/'app.tgz') as inner: inner.extractall(target)
        check_workspace_renewal(root, target)
        official_flow(root,target,args.oauth_probe,args.a2a_url,args.a2a_prompt_key,args.download_source)


if __name__=='__main__': main()
