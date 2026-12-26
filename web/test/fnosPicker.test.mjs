import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

const CLIENT_SOURCE = readFileSync(new URL('../public/plugins/fnos/client.js', import.meta.url), 'utf8')
const ORIGIN = 'https://nas.test:5666'

class FakeElement {
  constructor(tag, namespaceURI = null) {
    this.tagName = namespaceURI ? tag : tag.toUpperCase()
    this.localName = tag.toLowerCase()
    this.namespaceURI = namespaceURI
    this.parentNode = null
    this.childNodes = []
    this.attrs = new Map()
    this.listeners = new Map()
    this.dataset = {}
    this.style = {}
    this._classSet = new Set()
    this.classList = {
      add: (...names) => { for (const n of names) this._classSet.add(n); this._syncClass() },
      remove: (...names) => { for (const n of names) this._classSet.delete(n); this._syncClass() },
      contains: name => this._classSet.has(name),
    }
    if (this.localName === 'button') this.disabled = false
    this.value = ''
    this.checked = false
    this.open = false
    this.hidden = false
    this.type = ''
  }

  _syncClass() {
    this.attrs.set('class', [...this._classSet].join(' '))
  }

  get className() { return [...this._classSet].join(' ') }
  set className(value) {
    this._classSet = new Set(String(value).split(/\s+/).filter(Boolean))
    this._syncClass()
  }

  get children() { return this.childNodes.filter(node => node instanceof FakeElement) }
  get attributes() { return [...this.attrs].map(([name, value]) => ({ name, value })) }

  get nextElementSibling() {
    if (!this.parentNode) return null
    const siblings = this.parentNode.children
    return siblings[siblings.indexOf(this) + 1] || null
  }

  get textContent() { return this.childNodes.map(node => node.textContent).join('') }
  set textContent(value) { this.replaceChildren(String(value)) }

  setAttribute(name, value) {
    const str = String(value)
    if (name === 'class') this.className = str
    else this.attrs.set(name, str)
  }

  getAttribute(name) { return this.attrs.has(name) ? this.attrs.get(name) : null }
  hasAttribute(name) { return this.attrs.has(name) }
  removeAttribute(name) { this.attrs.delete(name); if (name === 'class') this._classSet.clear() }

  _insert(parent, node, index) {
    const child = node instanceof FakeElement
      ? node
      : { nodeType: 3, textContent: String(node) }
    if (child instanceof FakeElement && child.parentNode) {
      const oldList = child.parentNode.childNodes
      oldList.splice(oldList.indexOf(child), 1)
    }
    parent.childNodes.splice(index, 0, child)
    if (child instanceof FakeElement) child.parentNode = parent
    return child
  }

  appendChild(node) { return this._insert(this, node, this.childNodes.length) }
  append(...nodes) { for (const node of nodes) this.appendChild(node) }
  prepend(...nodes) {
    let index = 0
    for (const node of nodes) this._insert(this, node, index++)
  }

  after(node) {
    if (!this.parentNode) return
    const parent = this.parentNode
    if (node instanceof FakeElement && node.parentNode) {
      const oldList = node.parentNode.childNodes
      oldList.splice(oldList.indexOf(node), 1)
    }
    const at = parent.childNodes.indexOf(this)
    this._insert(parent, node, at + 1)
  }

  remove() {
    if (!this.parentNode) return
    const list = this.parentNode.childNodes
    list.splice(list.indexOf(this), 1)
    this.parentNode = null
  }

  contains(node) {
    for (let cur = node; cur; cur = cur.parentNode || null) {
      if (cur === this) return true
    }
    return false
  }

  replaceChildren(...nodes) {
    for (const child of this.childNodes) {
      if (child instanceof FakeElement) child.parentNode = null
    }
    this.childNodes = []
    this.append(...nodes)
  }

  cloneNode(deep = false) {
    const copy = new FakeElement(this.localName, this.namespaceURI)
    for (const [k, v] of this.attrs) copy.attrs.set(k, v)
    copy._classSet = new Set(this._classSet)
    copy.dataset = { ...this.dataset }
    if ('disabled' in this) copy.disabled = this.disabled
    copy.value = this.value
    if (deep) {
      for (const child of this.childNodes) {
        if (child instanceof FakeElement) copy.appendChild(child.cloneNode(true))
        else copy.appendChild(child.textContent)
      }
    }
    return copy
  }

  addEventListener(type, fn, options) {
    if (!this.listeners.has(type)) this.listeners.set(type, [])
    this.listeners.get(type).push({ fn, once: !!options?.once })
  }

  removeEventListener(type, fn) {
    const list = this.listeners.get(type) || []
    this.listeners.set(type, list.filter(item => item.fn !== fn))
  }

  dispatchEvent(event) {
    if (!event.target) event.target = this
    event.currentTarget = this
    const list = [...(this.listeners.get(event.type) || [])]
    for (const item of list) {
      item.fn.call(this, event)
      if (item.once) this.removeEventListener(event.type, item.fn)
      if (event._immediateStopped) break
    }
    return !event.defaultPrevented
  }

  click() {
    this.dispatchEvent(new FakeEvent('click'))
  }

  getClientRects() { return [{}] }
  focus() {}

  closest(selector) {
    for (let cur = this; cur; cur = cur.parentNode) {
      if (cur instanceof FakeElement && matchesSelector(cur, selector, cur.parentNode)) return cur
    }
    return null
  }

  querySelectorAll(selector) {
    return descendants(this).filter(el => matchesSelector(el, selector, this))
  }

  querySelector(selector) { return this.querySelectorAll(selector)[0] || null }
}

class FakeEvent {
  constructor(type, init = {}) {
    this.type = type
    Object.assign(this, init)
    this.defaultPrevented = false
    this._immediateStopped = false
  }
  preventDefault() { this.defaultPrevented = true }
  stopPropagation() {}
  stopImmediatePropagation() { this._immediateStopped = true }
}

function parseCompound(compound) {
  let rest = compound.trim()
  if (!rest) return false
  const tagMatch = rest.match(/^([a-zA-Z][\w-]*|\*)/)
  let tag = null
  if (tagMatch) { tag = tagMatch[1].toLowerCase(); rest = rest.slice(tagMatch[0].length) }
  const checks = []
  const re = /(\u005c.([\u005cw-]+)|#([\u005cw-]+)|\u005c[([^\u005c]=~\u005cs]+)(?:=("[^"]*"|'[^']*'|[^\u005c]]*))?\u005c])/g
  let match
  let last = 0
  while ((match = re.exec(rest))) {
    if (match.index !== last) return false
    last = match.index + match[0].length
    const cls = match[2]
    const id = match[3]
    const attr = match[4]
    const rawVal = match[5]
    if (cls) checks.push(el => el.classList.contains(cls))
    else if (id) checks.push(el => el.getAttribute('id') === id)
    else if (rawVal === undefined) checks.push(el => el.hasAttribute(attr))
    else {
      const val = rawVal.replace(/^(['"])(.*)\1$/, '$2')
      checks.push(el => el.getAttribute(attr) === val)
    }
  }
  if (last !== rest.length) return false
  return el => (tag === null || tag === '*' || el.localName === tag) && checks.every(check => check(el))
}

function splitOutsideBrackets(selector, separator) {
  const parts = []
  let buf = ''
  let depth = 0
  let quote = null
  for (const ch of selector) {
    if (quote) { buf += ch; if (ch === quote) quote = null; continue }
    if (ch === '"' || ch === "'") { quote = ch; buf += ch; continue }
    if (ch === '[') depth++
    if (ch === ']') depth--
    if (depth === 0 && (separator === ',' ? ch === ',' : /\s/.test(ch))) {
      if (buf.trim()) parts.push(buf.trim())
      buf = ''
      continue
    }
    buf += ch
  }
  if (buf.trim()) parts.push(buf.trim())
  return parts
}

function matchesSingleComplex(el, complex, scopeRoot) {
  if (complex.startsWith(':scope > ')) {
    const compound = parseCompound(complex.slice(10))
    return el.parentNode === scopeRoot && !!compound && compound(el)
  }
  const tokens = splitOutsideBrackets(complex, ' ')
  const lastFn = parseCompound(tokens[tokens.length - 1])
  if (!lastFn || !lastFn(el)) return false
  let cur = el.parentNode
  let index = tokens.length - 2
  while (index >= 0) {
    if (!cur || cur === scopeRoot?.parentNode) return false
    const fn = parseCompound(tokens[index])
    if (!fn || !fn(cur)) { cur = cur.parentNode; continue }
    index--
    cur = cur.parentNode
  }
  return true
}

function matchesSelector(el, selector, scopeRoot = null) {
  return splitOutsideBrackets(selector, ',').some(part => matchesSingleComplex(el, part, scopeRoot))
}

function descendants(root) {
  const out = []
  const visit = node => {
    for (const child of node.children || []) { out.push(child); visit(child) }
  }
  visit(root)
  return out
}

function makeStorage() {
  const map = new Map()
  return {
    getItem: key => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => { map.set(String(key), String(value)) },
    removeItem: key => { map.delete(key) },
    clear: () => map.clear(),
  }
}

function deferred() {
  let resolve
  const promise = new Promise(res => { resolve = res })
  return { promise, resolve }
}

function jsonResponse(data, status = 200) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => data,
    blob: async () => new Blob([JSON.stringify(data)]),
  }
}

function buildSearch(params) {
  return '?' + new URLSearchParams(params).toString()
}

function wrapBridge(value) {
  return JSON.stringify({ result: JSON.stringify(value) })
}

async function createEnv(options = {}) {
  const {
    isLan = false,
    userAgent = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/130.0.0.0',
    bridge = null,
    blockPopupOutsideGesture = true,
    fetchHook = null,
  } = options

  let now = 1_700_000_000_000
  let timerSeq = 0
  const timers = new Map()
  const realSetImmediate = setImmediate

  class ClockDate extends Date {
    constructor(...args) { super(...(args.length ? args : [now])) }
    static now() { return now }
  }

  const flush = async (rounds = 12) => {
    for (let i = 0; i < rounds; i++) await new Promise(resolve => realSetImmediate(resolve))
  }

  async function advance(ms) {
    const target = now + ms
    while (true) {
      let nextId = null
      let next = null
      for (const [id, t] of timers) {
        if (t.at <= target && (!next || t.at < next.at || (t.at === next.at && id < nextId))) {
          next = t
          nextId = id
        }
      }
      if (!next) break
      now = next.at
      if (next.interval > 0) next.at += next.interval
      else timers.delete(nextId)
      next.cb(...next.args)
      await flush()
    }
    now = target
    await flush()
  }

  const setTimeoutFn = (cb, ms = 0, ...args) => {
    const id = ++timerSeq
    timers.set(id, { at: now + Number(ms), interval: 0, cb, args })
    return id
  }
  const setIntervalFn = (cb, ms = 0, ...args) => {
    const id = ++timerSeq
    timers.set(id, { at: now + Number(ms), interval: Math.max(1, Number(ms)), cb, args })
    return id
  }
  const clearTimer = id => { timers.delete(id) }

  // Minimal picker mailbox matching supervisor PickerBridgeStore semantics.
  const issuedStates = new Set()
  const results = new Map()
  const grants = new Set()
  let stateSeq = 0

  function publish(state, search) {
    if (!issuedStates.has(state) || !state || typeof search !== 'string') return false
    issuedStates.delete(state)
    const params = new URLSearchParams(search.replace(/^\?/, ''))
    if (params.get('state') !== state) return false
    results.set(state, search)
    const appOk = params.get('appName') === 'kimicode'
    const method = params.get('method')
    if (params.get('status') === 'success' && appOk && (!method || method === 'pickUserFile')) {
      try {
        for (const p of JSON.parse(params.get('path') || '[]')) if (typeof p === 'string' && p.startsWith('/')) grants.add(p)
      } catch {}
    }
    return true
  }

  function takeResult(state) {
    if (!results.has(state)) return null
    const value = results.get(state)
    results.delete(state)
    return value
  }

  const document = new FakeElement('html')
  document.documentElement = document
  document.head = new FakeElement('head')
  document.body = new FakeElement('body')
  document.appendChild(document.head)
  document.appendChild(document.body)
  document.visibilityState = 'visible'
  document.createElement = tag => new FakeElement(tag)
  document.createElementNS = (ns, tag) => new FakeElement(tag, ns)

  const meta = (name, content) => {
    const m = new FakeElement('meta')
    m.setAttribute('name', name)
    m.setAttribute('content', content)
    m.content = content
    document.head.appendChild(m)
    return m
  }
  meta('fnos-instance', 'abcd')
  meta('kimi-csrf', 'test-csrf')
  if (isLan) meta('fnos-entry', 'lan')

  const sidebarActions = new FakeElement('div')
  sidebarActions.className = 'sidebar-actions'
  document.body.appendChild(sidebarActions)

  const composer = new FakeElement('div')
  composer.className = 'composer'
  const toolbarLeft = new FakeElement('div')
  toolbarLeft.className = 'toolbar-left'
  const input = new FakeElement('input')
  input.className = 'file-input-hidden'
  input.setAttribute('type', 'file')
  toolbarLeft.appendChild(input)
  composer.appendChild(toolbarLeft)
  document.body.appendChild(composer)

  const inputUploads = []
  input.addEventListener('change', () => {
    for (const file of input.files || []) {
      inputUploads.push(file.name)
      const pill = new FakeElement('span')
      pill.className = 'attachment-pill'
      pill.setAttribute('data-attachment-name', file.name)
      document.body.appendChild(pill)
    }
  })

  const menu = new FakeElement('div')
  menu.className = 'add-menu'
  const scroll = new FakeElement('div')
  scroll.className = 'am-scroll'
  const firstEntry = new FakeElement('div')
  firstEntry.className = 'am-entry'
  const firstButton = new FakeElement('button')
  firstButton.className = 'am-row'
  firstButton.setAttribute('type', 'button')
  const iconBox = new FakeElement('span')
  iconBox.className = 'am-icon'
  const svg = new FakeElement('svg', 'http://www.w3.org/2000/svg')
  svg.setAttribute('viewBox', '0 0 24 24')
  const svgPath = new FakeElement('path', 'http://www.w3.org/2000/svg')
  svgPath.setAttribute('d', 'm20 12-8-8-8 8')
  svg.appendChild(svgPath)
  iconBox.appendChild(svg)
  const nameSpan = new FakeElement('span')
  nameSpan.className = 'am-name'
  nameSpan.textContent = '文件'
  const descSpan = new FakeElement('span')
  descSpan.className = 'am-desc'
  descSpan.textContent = '上传文件'
  firstButton.append(iconBox, nameSpan, descSpan)
  firstEntry.appendChild(firstButton)
  scroll.appendChild(firstEntry)
  menu.appendChild(scroll)
  document.body.appendChild(menu)

  const windowListeners = new Map()
  const openedCalls = []
  const popups = []
  const apiCalls = []
  const uploads = []
  let inGesture = false

  function makePopup() {
    const popup = {
      closed: false,
      document: { title: '' },
      location: {
        href: 'about:blank',
        replace(u) { popup.location.href = String(u) },
      },
      close() { popup.closed = true },
    }
    popups.push(popup)
    return popup
  }

  const localStorage = makeStorage()
  const sessionStorage = makeStorage()

  const location = new URL(`${ORIGIN}/app/kimicode/web/`)
  const locationObj = {
    href: location.href,
    origin: location.origin,
    host: location.host,
    hostname: location.hostname,
    port: location.port,
    protocol: location.protocol,
    pathname: location.pathname,
    search: '',
    reload() {},
  }

  const rawFetch = async (input, init = {}) => {
    const url = new URL(typeof input === 'string' || input instanceof URL ? String(input) : input.url, locationObj.href)
    const method = String(init.method || 'GET').toUpperCase()
    const headers = new Headers(init.headers || (input && input.headers) || undefined)
    const csrf = headers.get('x-kimicode-csrf')
    const body = typeof init.body === 'string' ? init.body : ''
    apiCalls.push({ url: url.href, pathname: url.pathname, method, csrf, body })

    if (fetchHook) {
      const custom = await fetchHook(url, method, body, { jsonResponse, publish, takeResult })
      if (custom !== undefined) return custom
    }

    if (url.pathname.endsWith('/api/plugin/fnos/state') || url.pathname.endsWith('/web/api/plugin/fnos/state')) {
      return jsonResponse({ authorized: true, paths: ['/vol1/proj'], instance: 'abcd' })
    }
    if (url.pathname.endsWith('/plugin/fnos/pick-begin') && method === 'POST') {
      const state = (++stateSeq).toString(16).padStart(8, '0').repeat(8)
      issuedStates.add(state)
      return jsonResponse({ state })
    }
    if (url.pathname.endsWith('/plugin/fnos/auth-result')) {
      if (method === 'POST') {
        const parsed = JSON.parse(body || '{}')
        return publish(parsed.state, parsed.search)
          ? jsonResponse({ ok: true })
          : jsonResponse({ ok: false }, 404)
      }
      const state = url.searchParams.get('state')
      const search = takeResult(state)
      return jsonResponse(search ? { ok: true, state, search } : { ok: false })
    }
    if (url.pathname.endsWith('/plugin/fnos/file') && method === 'POST') {
      const { path } = JSON.parse(body || '{}')
      if (!path) return jsonResponse({ error: 'NAS 文件路径无效' }, 400)
      if (isLan) {
        const inWorkspace = path.startsWith('/vol1/proj/')
        if (!inWorkspace && !grants.delete(path)) {
          return jsonResponse({ error: '内网入口仅可读取项目目录内文件，或本次选择器刚授权的文件' }, 403)
        }
      } else if (path.endsWith('denied.txt')) {
        return jsonResponse({ error: 'NAS 文件不在已授权工作区内' }, 403)
      }
      uploads.push({ path, csrf })
      return { ok: true, status: 200, blob: async () => new Blob([`bytes:${path}`], { type: 'application/octet-stream' }), json: async () => ({}) }
    }
    if (url.pathname.endsWith('/api/csrf')) return jsonResponse({ token: 'refreshed-csrf', expires_in: 1800 })
    if (url.pathname.includes('manifest.json')) return jsonResponse({ id: 'fnos', name: '飞牛适配增强', version: '0.4.0' })
    if (url.pathname.startsWith('/app-auth/')) return jsonResponse({ error: 'not a picker page in unit harness' }, 404)
    return jsonResponse({ code: 0, data: { items: [{ root: '/vol1/proj' }] } })
  }

  class FakeWebSocket {
    addEventListener() {}
    removeEventListener() {}
    close() {}
  }

  class FakeDataTransfer {
    constructor() {
      const files = []
      this.items = { add: file => { files.push(file) } }
      this.files = files
    }
  }

  class MutationObserverStub {
    observe() {}
    disconnect() {}
  }

  const sandbox = {
    console,
    Date: ClockDate,
    setTimeout: setTimeoutFn,
    clearTimeout: clearTimer,
    setInterval: setIntervalFn,
    clearInterval: clearTimer,
    document,
    navigator: { userAgent },
    location: locationObj,
    history: { state: null, replaceState() {} },
    localStorage,
    sessionStorage,
    Headers,
    Request,
    File,
    Blob,
    DataTransfer: FakeDataTransfer,
    URL,
    URLSearchParams,
    AbortSignal,
    Event: FakeEvent,
    KeyboardEvent: FakeEvent,
    Element: FakeElement,
    MutationObserver: MutationObserverStub,
    Option: class extends FakeElement { constructor(text, value) { super('option'); this.textContent = text; this.value = value } },
    WebSocket: FakeWebSocket,
    XMLHttpRequest: class FakeXMLHttpRequest {
      open() {}
      send() {}
      setRequestHeader() {}
      addEventListener() {}
    },
    fetch: rawFetch,
    open(url, target, features) {
      const call = { url, target, features, inGesture }
      openedCalls.push(call)
      if (blockPopupOutsideGesture && !inGesture) return null
      return makePopup()
    },
    addEventListener(type, fn, options) {
      if (!windowListeners.has(type)) windowListeners.set(type, [])
      windowListeners.get(type).push({ fn, once: !!options?.once })
    },
    removeEventListener(type, fn) {
      const list = windowListeners.get(type) || []
      windowListeners.set(type, list.filter(item => item.fn !== fn))
    },
    dispatchEvent(event) {
      const list = [...(windowListeners.get(event.type) || [])]
      for (const item of list) {
        item.fn(event)
        if (item.once) sandbox.removeEventListener(event.type, item.fn)
      }
      return true
    },
  }
  sandbox.window = sandbox
  sandbox.parent = sandbox
  sandbox.self = sandbox
  sandbox.globalThis = sandbox
  if (bridge) sandbox.flutter_inappwebview = bridge

  vm.createContext(sandbox)
  vm.runInContext(CLIENT_SOURCE, sandbox, { filename: 'client.js' })
  await flush()

  function clickNas() {
    const btn = document.querySelector('.fnos-nas-button')
    assert.ok(btn, 'NAS menu button should be rendered after authorized state loads')
    inGesture = true
    try { btn.dispatchEvent(new FakeEvent('click')) } finally { inGesture = false }
    return btn
  }

  function emitWindowMessage(data, origin = ORIGIN, source = null) {
    sandbox.dispatchEvent(new FakeEvent('message', { origin, data, source }))
  }

  function notices() {
    return document.querySelectorAll('.fnos-notice').map(n => ({ text: n.textContent, tone: n.dataset.tone }))
  }

  async function serverPostCallback(search) {
    const params = new URLSearchParams(search.replace(/^\?/, ''))
    const res = await rawFetch(`${ORIGIN}/app/kimicode${isLan ? '/web' : ''}/api/plugin/fnos/auth-result`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ state: params.get('state'), search }),
    })
    return res
  }

  return {
    sandbox,
    document,
    window: sandbox,
    input,
    inputUploads,
    popups,
    openedCalls,
    apiCalls,
    uploads,
    now: () => now,
    advance,
    flush,
    clickNas,
    emitWindowMessage,
    notices,
    publish,
    serverPostCallback,
    localStorage,
  }
}

test('原生 pickUserFile 挂起有界超时、忽略迟到回调并可重试成功', async () => {
  let calls = 0
  let lateResolve
  const bridge = {
    callHandler(method) {
      if (method === 'getAppMessage') return Promise.resolve(wrapBridge({ appApi: 'v1.2' }))
      if (method === 'pickUserFile') {
        calls++
        if (calls === 1) return new Promise(res => { lateResolve = res })
        return Promise.resolve(wrapBridge({ code: 0, msg: '', data: ['/vol1/docs/second.txt'] }))
      }
      return Promise.resolve(null)
    },
  }
  const env = await createEnv({
    bridge,
    userAgent: 'Mozilla/5.0 (Linux; Android 14) FNAppType/Android FNAppVer/1.38.0',
  })
  await env.advance(10)

  env.clickNas()
  await env.flush()
  assert.equal(calls, 1)
  assert.equal(env.openedCalls.length, 0, '原生选择不应预开或打开网页窗口')
  assert.equal(env.document.querySelector('.fnos-pick-overlay'), null)

  await env.advance(60_000)
  env.clickNas()
  await env.flush()
  assert.equal(calls, 1, '原生选择进行中重复点击不应重入')
  assert.ok(!env.notices().some(n => n.text.includes('超时')), '正常选择窗口内不应过早超时')

  await env.advance(5 * 60 * 1000)
  assert.ok(env.notices().some(n => n.tone === 'error' && n.text.includes('超时')), `桥挂起应有超时提示: ${JSON.stringify(env.notices())}`)
  assert.ok(!env.notices().some(n => n.text.includes('已取消')))

  // 用户手动重试：超时后 activePickCancel 已清，第二次调用原生成功。
  env.clickNas()
  await env.flush()
  assert.equal(calls, 2, '超时后应能再次触发原生选择')
  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/docs/second.txt'])
  assert.equal(env.inputUploads.filter(n => n === 'second.txt').length, 1)

  // 第一次挂起调用的迟到结果不得触发二次上传或错误提示。
  lateResolve(wrapBridge({ code: 0, msg: '', data: ['/vol1/late.txt'] }))
  await env.flush()
  await env.advance(3000)
  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/docs/second.txt'], '迟到原生结果不得二次上传')
  assert.equal(env.apiCalls.filter(c => c.pathname.endsWith('/file')).length, 1)
})

test('原生取消返回形状与取消 reject 静默结束、不打开网页选择器', async () => {
  const outcomes = [
    () => Promise.resolve(wrapBridge({ code: 1, msg: 'Operation failed', data: [] })),
    () => Promise.resolve(wrapBridge({ code: 0, data: [] })),
    () => Promise.reject(new Error('用户取消')),
  ]
  let calls = 0
  const bridge = {
    callHandler(method) {
      if (method === 'getAppMessage') return Promise.resolve(wrapBridge({ appApi: 'v1.2' }))
      if (method === 'pickUserFile') return outcomes[calls++]()
      return Promise.resolve(null)
    },
  }
  const env = await createEnv({
    bridge,
    userAgent: 'Mozilla/5.0 (Linux; Android 14) FNAppType/Android FNAppVer/1.38.0',
  })
  await env.advance(10)
  for (let i = 1; i <= 3; i++) {
    env.clickNas()
    await env.flush()
    await env.advance(100)
    assert.equal(calls, i)
  }
  assert.equal(env.uploads.length, 0)
  assert.equal(env.openedCalls.length, 0)
  assert.equal(env.document.querySelector('.fnos-pick-overlay'), null)
  assert.ok(!env.notices().some(n => n.tone === 'error'), `取消不得报错: ${JSON.stringify(env.notices())}`)
})

test('冷启动探测中原生成功即关预开弹窗，不残留额外弹窗', async () => {
  const bridge = {
    callHandler(method) {
      if (method === 'getAppMessage') return Promise.resolve(wrapBridge({ appApi: 'v1.2' }))
      if (method === 'pickUserFile') return Promise.resolve(wrapBridge({ code: 0, data: ['/vol1/pics/a.jpg'] }))
      return Promise.resolve(null)
    },
  }
  const env = await createEnv({
    bridge: null,
    userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) FNAppVer/1.38.0',
  })
  // 桥事件晚于脚本加载，使点击时 nativeBridgeState 尚未就绪而 nativeBridgePending 未完成。
  const appInfo = deferred()
  const pendingBridge = {
    callHandler(method, ...args) {
      if (method === 'getAppMessage') return appInfo.promise
      return bridge.callHandler(method, ...args)
    },
  }
  env.window.flutter_inappwebview = pendingBridge
  env.window.dispatchEvent(new FakeEvent('flutterInAppWebViewPlatformReady'))
  await env.flush()

  env.clickNas()
  assert.equal(env.openedCalls.length, 1, '非 App WebView 冷启动预开弹窗须在点击手势内同步完成')
  assert.equal(env.openedCalls[0].inGesture, true)
  const prePopup = env.popups[0]

  appInfo.resolve(wrapBridge({ appApi: 'v1.2' }))
  await env.advance(10)
  assert.equal(prePopup.closed, true, '原生选择接管前应关闭预开的空白弹窗')
  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/pics/a.jpg'])
  assert.equal(env.openedCalls.length, 1, '原生成功不得再打开第二个窗口')
})

test('桌面原生桥延时失败导致 window.open 被拦时，下一次点击可直接预开网页选择器恢复', async () => {
  const bridge = {
    callHandler(method) {
      if (method === 'getAppMessage') return Promise.resolve(wrapBridge({ appApi: 'v1.2' }))
      if (method === 'pickUserFile') return Promise.reject(new Error('native bridge transport broken'))
      return Promise.resolve(null)
    },
  }
  const env = await createEnv({ bridge })
  await env.advance(10)

  env.clickNas()
  await env.flush()
  assert.equal(env.openedCalls.length >= 1, true, '原生失败后会尝试回退网页选择器')
  assert.ok(env.openedCalls.every(c => !c.inGesture), '已就绪原生桥直调阶段不预开空白弹窗')
  assert.equal(env.popups.filter(p => !p.closed).length, 0, '被拦截失败不得残留窗口或锁死')

  // 严格弹窗拦截环境下，下一次明确点击必须在手势内同步打开弹窗并成功完成网页授权。
  env.clickNas()
  assert.ok(env.openedCalls.at(-1).inGesture, '重试点击须在用户手势内同步 window.open')
  await env.advance(100)
  const webPopup = env.popups.find(p => p.location.href.includes('/app-auth/pick-user-file'))
  assert.ok(webPopup, `重试后预开弹窗应被导航到飞牛选择页: ${JSON.stringify(env.popups.map(p => p.location.href))}`)
  const pickerUrl = new URL(webPopup.location.href)
  const state = pickerUrl.searchParams.get('state')
  assert.ok(state, 'state 必须来自后端 pick-begin')
  assert.ok(pickerUrl.searchParams.get('redirectUri').endsWith('/app/kimicode/plugins/fnos/callback.html'))

  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/docs/ok.pdf'] },
  })
  await env.flush()
  await env.advance(100)
  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/docs/ok.pdf'])
  assert.ok(env.notices().some(n => n.tone === 'success'))
})

test('fnOS App 内原生桥失败回退全屏 iframe 而不是被拦截的 window.open', async () => {
  const bridge = {
    callHandler(method) {
      if (method === 'getAppMessage') return Promise.resolve(wrapBridge({ appApi: 'v1.2' }))
      if (method === 'pickUserFile') return Promise.reject(new Error('native bridge transport broken'))
      return Promise.resolve(null)
    },
  }
  const env = await createEnv({
    bridge,
    userAgent: 'Mozilla/5.0 (Linux; Android 14) FNAppType/Android FNAppVer/1.38.0',
  })
  await env.advance(10)
  env.clickNas()
  await env.advance(100)

  assert.equal(env.openedCalls.length, 0, 'App WebView 回退网页选择器不得使用 window.open')
  const overlay = env.document.querySelector('.fnos-pick-overlay')
  assert.ok(overlay, '应打开全屏 iframe 选择器')
  const frame = overlay.querySelector('iframe.fnos-pick-frame')
  assert.ok(frame && frame.src.includes('/app-auth/pick-user-file'))
  const state = new URL(frame.src).searchParams.get('state')
  assert.ok(state)

  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/pics/a.jpg', '/vol1/pics/a.jpg'] },
  }, ORIGIN, frame.contentWindow)
  await env.advance(100)
  assert.equal(env.document.querySelector('.fnos-pick-overlay'), null)
  assert.equal(env.uploads.filter(u => u.path === '/vol1/pics/a.jpg').length, 1, '重复路径与单通道重复结果不得重复上传')
})

test('关窗宽限在后台轮询在途时仍直读信箱，结果晚到不误判取消且只上传一次', async () => {
  let getCount = 0
  const firstGet = deferred()
  const secondGet = deferred()

  const env = await createEnv({
    fetchHook: async (url, method) => {
      if (!url.pathname.endsWith('/plugin/fnos/auth-result') || method !== 'GET') return undefined
      getCount++
      if (getCount === 1) return firstGet.promise
      if (getCount === 2) return secondGet.promise
      return jsonResponse({ ok: false })
    },
  })

  env.clickNas()
  await env.advance(50)
  const popup = env.popups[0]
  assert.ok(popup && !popup.closed)
  const state = new URL(popup.location.href).searchParams.get('state')
  assert.ok(state)
  assert.ok(getCount >= 1, '选择开始后应已有后台信箱轮询')

  // 用户在结果到达前后关闭窗口；后台第 1 次 GET 仍在挂起（pollingServer 锁占用）。
  popup.close()
  // 宽限（400ms 检测 + 900ms 等待）内不得直接判取消；到期应绕过锁发起第 2 次信箱读取。
  await env.advance(3000)
  assert.ok(getCount >= 2, `关窗宽限必须直接查询信箱，不能被 pollingServer 锁跳过（getCount=${getCount}）`)

  // 结果在宽限直读尚未结束时到达后端响应；随后旧的后台轮询才返回空结果。
  const search = buildSearch({
    method: 'pickUserFile',
    status: 'success',
    appName: 'kimicode',
    state,
    path: JSON.stringify(['/vol1/docs/race.txt']),
  })
  secondGet.resolve(jsonResponse({ ok: true, state, search }))
  firstGet.resolve(jsonResponse({ ok: false }))
  await env.flush()
  await env.advance(1500)

  // 重复通道（postMessage 迟到副本）也不得二次上传。
  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/docs/race.txt'] },
  }, ORIGIN, popup)
  await env.advance(1000)

  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/docs/race.txt'], '关窗与结果到达竞态下结果应保留且只上传一次')
})

test('后台轮询已消费信箱但响应晚于宽限空响应时，关窗宽限不提前误判取消', async () => {
  const firstServerReadGate = deferred()
  let getCount = 0
  let deliverFirstGet = null
  let expectedSearch = ''

  const env = await createEnv({
    fetchHook: async (url, method, _body, { jsonResponse, takeResult }) => {
      if (!url.pathname.endsWith('/plugin/fnos/auth-result') || method !== 'GET') return undefined
      getCount++
      if (getCount === 1) {
        const state = url.searchParams.get('state')
        await firstServerReadGate.promise
        // 模拟服务端第 1 个 GET 已从一次性信箱取走结果，但响应包在网络中滞留。
        const taken = takeResult(state)
        assert.equal(taken, expectedSearch)
        return new Promise(resolve => {
          deliverFirstGet = () => resolve(jsonResponse({ ok: true, state, search: taken }))
        })
      }
      return undefined
    },
  })

  env.clickNas()
  await env.advance(50)
  const popup = env.popups[0]
  const state = new URL(popup.location.href).searchParams.get('state')
  expectedSearch = buildSearch({
    method: 'pickUserFile',
    status: 'success',
    appName: 'kimicode',
    state,
    path: JSON.stringify(['/vol1/docs/inflight-consume.txt']),
  })

  await env.serverPostCallback(expectedSearch)
  firstServerReadGate.resolve()
  await env.flush()
  assert.ok(deliverFirstGet, '第 1 次后台轮询应已在服务端消费信箱并挂起响应')
  assert.equal(getCount, 1)

  popup.close()
  await env.advance(1400)
  assert.ok(getCount >= 2, '宽限直读应已实际查询过已被第 1 次轮询取空的信箱')
  assert.equal(env.uploads.length, 0, '在途结果响应尚未送达时不应提前上传或结算')

  deliverFirstGet()
  await env.flush()
  await env.advance(3000)

  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/docs/inflight-consume.txt'], '后台轮询已消费的有效结果不得被宽限取消丢弃')
  assert.equal(env.uploads.length, 1)
  assert.ok(!env.notices().some(n => n.tone === 'error'), `不应误报选择错误: ${JSON.stringify(env.notices())}`)
})

test('关窗前回调已写入一次性信箱时即使后台轮询在途也不丢结果', async () => {
  let holdFirst = true
  const firstGet = deferred()
  const env = await createEnv({
    fetchHook: async (url, method) => {
      if (!url.pathname.endsWith('/plugin/fnos/auth-result') || method !== 'GET') return undefined
      if (holdFirst) { holdFirst = false; return firstGet.promise }
      return undefined
    },
  })
  env.clickNas()
  await env.advance(50)
  const popup = env.popups[0]
  const state = new URL(popup.location.href).searchParams.get('state')

  // callback.js 写后端信箱与 localStorage、postMessage 前 opener 已断开（模拟跨源跳转断 opener）。
  const search = buildSearch({
    method: 'pickUserFile',
    status: 'success',
    appName: 'kimicode',
    state,
    path: JSON.stringify(['/vol1/docs/mailbox.txt']),
  })
  await env.serverPostCallback(search)
  popup.close()
  await env.advance(3000)
  firstGet.resolve(jsonResponse({ ok: false }))
  await env.advance(200)

  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/docs/mailbox.txt'])
})

test('手动关窗无结果静默取消并清忙；旧 state、错源与取消结果不误报不串次', async () => {
  const env = await createEnv()
  env.clickNas()
  await env.advance(50)
  const popup1 = env.popups[0]
  const state1 = new URL(popup1.location.href).searchParams.get('state')
  popup1.close()
  await env.advance(3000)
  assert.ok(!env.notices().some(n => n.tone === 'error'), `手动关窗不应报错: ${JSON.stringify(env.notices())}`)
  assert.equal(env.uploads.length, 0)

  // 第二次选择
  env.clickNas()
  await env.advance(50)
  const popup2 = env.popups.at(-1)
  const state2 = new URL(popup2.location.href).searchParams.get('state')
  assert.ok(state2 && state2 !== state1)

  // 第一次选择的迟到回调（postMessage 与 localStorage）不得影响第二次选择。
  const latePayload = {
    type: 'kimicode:fnos-pick-result',
    state: state1,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/late1.txt'] },
  }
  env.emitWindowMessage(latePayload, ORIGIN, popup1)
  env.localStorage.setItem('kimicode.fnos-pick-result', JSON.stringify(latePayload))
  env.window.dispatchEvent(new FakeEvent('storage', { key: 'kimicode.fnos-pick-result', newValue: JSON.stringify(latePayload) }))
  // 错源伪造第二次 state 也不得接受
  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state: state2,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/forged.txt'] },
  }, 'https://evil.invalid', null)
  await env.advance(1000)
  assert.equal(env.uploads.length, 0)

  // 网关返回的不同取消拼写均静默处理（逐个独立验证）。
  for (const [status, error] of [['cancel', 'access_denied'], ['cancelled', ''], ['canceled', 'user_canceled'], ['cancel', 'user_canceled']]) {
    const currentPopup = env.popups.at(-1)
    const currentState = new URL(currentPopup.location.href).searchParams.get('state')
    env.emitWindowMessage({
      type: 'kimicode:fnos-pick-result',
      state: currentState,
      ts: env.now(),
      result: { status, error, appName: 'kimicode', method: 'pickUserFile', path: [] },
    })
    await env.flush()
    assert.ok(!env.notices().some(n => n.tone === 'error'), `取消结果不得误报为错误 (${status}/${error}): ${JSON.stringify(env.notices())}`)
    assert.equal(env.uploads.length, 0)
    env.clickNas()
    await env.advance(50)
  }

  // 非取消的 access_denied 权限失败仍需提示权限问题（当前已在上一轮重新打开选择器）。
  const popup3 = env.popups.at(-1)
  const state3 = new URL(popup3.location.href).searchParams.get('state')
  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state: state3,
    ts: env.now(),
    result: { status: 'error', error: 'access_denied', appName: 'kimicode', method: 'pickUserFile', path: [] },
  })
  await env.flush()
  assert.ok(env.notices().some(n => n.text.includes('权限')))

  // 权限失败后再次选择并上传成功。
  env.clickNas()
  await env.advance(50)
  const popup4 = env.popups.at(-1)
  const state4 = new URL(popup4.location.href).searchParams.get('state')
  assert.ok(state4 && state4 !== state3, '重选必须重新向后端 pick-begin 获取 state')
  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state: state4,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/proj/ok.txt'] },
  })
  await env.advance(100)
  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/proj/ok.txt'])
  assert.ok(env.apiCalls.filter(c => c.pathname.endsWith('/plugin/fnos/file')).every(c => c.csrf === 'test-csrf'))
})

test('网页选择超时后忽略迟到消息，后续选择使用新 state 不受影响', async () => {
  const env = await createEnv()
  env.clickNas()
  await env.advance(100)
  const popup1 = env.popups[0]
  const state1 = new URL(popup1.location.href).searchParams.get('state')

  await env.advance(10 * 60 * 1000 + 2000)
  assert.ok(env.notices().some(n => n.text.includes('超时')), `超时应有提示: ${JSON.stringify(env.notices())}`)
  assert.ok(popup1.closed, '超时后应清理弹窗')

  // 超时后的迟到 postMessage 不得上传
  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state: state1,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/late-after-timeout.txt'] },
  })
  await env.advance(500)
  assert.equal(env.uploads.length, 0)

  // 新选择使用新 state，旧 localStorage 残留也不串入
  env.localStorage.setItem('kimicode.fnos-pick-result', JSON.stringify({
    type: 'kimicode:fnos-pick-result',
    state: state1,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/late-after-timeout.txt'] },
  }))
  env.clickNas()
  await env.advance(100)
  const popup2 = env.popups.at(-1)
  const state2 = new URL(popup2.location.href).searchParams.get('state')
  assert.ok(state2 && state2 !== state1)
  await env.advance(1500)
  assert.equal(env.uploads.length, 0)

  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state: state2,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/fresh.txt'] },
  })
  await env.advance(100)
  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/fresh.txt'])
})

test('LAN 入口保留一次性后端 state、localStorage 回传与 LAN 文件授权路径', async () => {
  const env = await createEnv({ isLan: true })
  env.localStorage.setItem('kimicode.fnos-auth-base', 'http://gateway.test:5666')

  env.clickNas()
  await env.advance(100)
  assert.equal(env.openedCalls.length, 1)
  assert.equal(env.openedCalls[0].inGesture, true)
  const popup = env.popups[0]
  const pickerUrl = new URL(popup.location.href)
  assert.equal(pickerUrl.origin, 'http://gateway.test:5666')
  assert.equal(pickerUrl.pathname, '/app-auth/pick-user-file')
  assert.ok(pickerUrl.searchParams.get('redirectUri').endsWith('/app/kimicode/web/_plugins/fnos/callback.html'))
  const state = pickerUrl.searchParams.get('state')
  assert.ok(state)

  // 跨源跳转后 window.opener 丢失：走 localStorage + 后端信箱，LAN file 依赖服务端 publish 写入的 grant。
  const search = buildSearch({
    method: 'pickUserFile',
    status: 'success',
    appName: 'kimicode',
    state,
    path: JSON.stringify(['/vol1/shared/outside.txt']),
  })
  const payload = {
    type: 'kimicode:fnos-pick-result',
    state,
    ts: env.now(),
    search,
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: ['/vol1/shared/outside.txt'] },
  }
  await env.serverPostCallback(search)
  env.localStorage.setItem('kimicode.fnos-pick-result', JSON.stringify(payload))
  env.window.dispatchEvent(new FakeEvent('focus'))
  await env.advance(200)

  assert.deepEqual(env.uploads.map(u => u.path), ['/vol1/shared/outside.txt'])
  assert.ok(env.uploads.every(u => u.csrf === null), 'LAN 请求不应附加管理 CSRF')
  assert.ok(env.apiCalls.filter(c => c.method === 'POST' || c.url.includes('auth-result')).every(c => c.pathname.startsWith('/app/kimicode/web/api/plugin/fnos/')), 'LAN 不得调用网关管理插件接口')
  assert.ok(!env.apiCalls.some(c => c.pathname === '/app/kimicode/api/csrf'))
})
