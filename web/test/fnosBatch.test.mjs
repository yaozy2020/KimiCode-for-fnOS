import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

const CLIENT_SOURCE = readFileSync(new URL('../public/plugins/fnos/client.js', import.meta.url), 'utf8')
const ORIGIN = 'https://nas.test:5666'
const MIB = 1024 * 1024

class FakeElement {
  constructor(tag, namespaceURI = null) {
    this.tagName = namespaceURI ? tag : tag.toUpperCase()
    this.localName = tag.toLowerCase()
    this.namespaceURI = namespaceURI
    this.parentNode = null
    this.childNodes = []
    this.attrs = new Map()
    this.listeners = new Map()
    this.dataset = new Proxy({}, {
      set: (target, prop, value) => {
        target[prop] = String(value)
        const attr = 'data-' + String(prop).replace(/[A-Z]/g, ch => '-' + ch.toLowerCase())
        this.attrs.set(attr, String(value))
        return true
      },
    })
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

  _syncClass() { this.attrs.set('class', [...this._classSet].join(' ')) }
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
    const child = node instanceof FakeElement ? node : { nodeType: 3, textContent: String(node) }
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
  prepend(...nodes) { let index = 0; for (const node of nodes) this._insert(this, node, index++) }
  after(node) {
    if (!this.parentNode) return
    const parent = this.parentNode
    if (node instanceof FakeElement && node.parentNode) {
      const oldList = node.parentNode.childNodes
      oldList.splice(oldList.indexOf(node), 1)
    }
    this._insert(parent, node, parent.childNodes.indexOf(this) + 1)
  }
  remove() {
    if (!this.parentNode) return
    const list = this.parentNode.childNodes
    list.splice(list.indexOf(this), 1)
    this.parentNode = null
  }
  contains(node) {
    for (let cur = node; cur; cur = cur.parentNode || null) if (cur === this) return true
    return false
  }
  replaceChildren(...nodes) {
    for (const child of this.childNodes) if (child instanceof FakeElement) child.parentNode = null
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
    for (const item of [...(this.listeners.get(event.type) || [])]) {
      item.fn.call(this, event)
      if (item.once) this.removeEventListener(event.type, item.fn)
      if (event._immediateStopped) break
    }
    return !event.defaultPrevented
  }
  click() { this.dispatchEvent(new FakeEvent('click')) }
  getClientRects() { return [{}] }
  focus() {}
  closest(selector) {
    for (let cur = this; cur; cur = cur.parentNode) {
      if (cur instanceof FakeElement && matchesSelector(cur, selector, cur.parentNode)) return cur
    }
    return null
  }
  querySelectorAll(selector) { return descendants(this).filter(el => matchesSelector(el, selector, this)) }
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
    const [, , cls, id, attr, rawVal] = match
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

function jsonResponse(data, status = 200) {
  return { ok: status >= 200 && status < 300, status, json: async () => data, blob: async () => new Blob([JSON.stringify(data)]) }
}

function wrapBridge(value) { return JSON.stringify({ result: JSON.stringify(value) }) }

function deferred() {
  let resolve
  const promise = new Promise(res => { resolve = res })
  return { promise, resolve }
}

async function createBatchEnv({ paths = [], fetchFile = null, isLan = false, userAgent = 'Mozilla/5.0 (Linux; Android 14) FNAppType/Android FNAppVer/1.38.0' } = {}) {
  let now = 1_700_000_000_000
  let timerSeq = 0
  const timers = new Map()
  const realSetImmediate = setImmediate

  class ClockDate extends Date {
    constructor(...args) { super(...(args.length ? args : [now])) }
    static now() { return now }
  }

  const flush = async (rounds = 15) => {
    for (let i = 0; i < rounds; i++) await new Promise(resolve => realSetImmediate(resolve))
  }
  const advance = async ms => {
    await flush()
    const target = now + ms
    while (true) {
      await flush()
      let nextId = null
      let next = null
      for (const [id, t] of timers) {
        if (t.at <= target && (!next || t.at < next.at || (t.at === next.at && id < nextId))) { next = t; nextId = id }
      }
      if (!next) break
      now = next.at
      if (next.interval > 0) next.at += next.interval
      else timers.delete(nextId)
      next.cb(...next.args)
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
  }
  meta('fnos-instance', 'abcd')
  meta('kimi-csrf', 'batch-csrf')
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
  let changeEvents = 0
  input.addEventListener('change', () => {
    changeEvents++
    for (const file of input.files || []) {
      inputUploads.push({ name: file.name, size: file.size })
      const pill = new FakeElement('span')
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
  const nameSpan = new FakeElement('span')
  nameSpan.className = 'am-name'
  nameSpan.textContent = '文件'
  firstButton.append(iconBox, nameSpan)
  firstEntry.appendChild(firstButton)
  scroll.appendChild(firstEntry)
  menu.appendChild(scroll)
  document.body.appendChild(menu)

  const windowListeners = new Map()
  const popups = []
  const fileRequests = []
  const storageMap = new Map()
  const storage = {
    getItem: key => (storageMap.has(key) ? storageMap.get(key) : null),
    setItem: (key, value) => { storageMap.set(String(key), String(value)) },
    removeItem: key => { storageMap.delete(key) },
  }
  const locationObj = {
    href: `${ORIGIN}/app/kimicode/web/`,
    origin: ORIGIN,
    host: 'nas.test:5666',
    hostname: 'nas.test',
    port: '5666',
    protocol: 'https:',
    pathname: '/app/kimicode/web/',
    search: '',
    reload() {},
  }

  const rawFetch = async (urlInput, init = {}) => {
    const url = new URL(String(urlInput), locationObj.href)
    const method = String(init.method || 'GET').toUpperCase()
    const headers = new Headers(init.headers || undefined)
    if (url.pathname.endsWith('/plugin/fnos/state')) {
      return jsonResponse({ authorized: true, paths: ['/vol1/proj'], instance: 'abcd' })
    }
    if (url.pathname.endsWith('/api/v1/workspaces')) {
      return jsonResponse({ code: 0, data: { items: [{ root: '/vol1/proj' }] } })
    }
    if (url.pathname.endsWith('/plugin/fnos/pick-begin') && method === 'POST') {
      return jsonResponse({ state: '0123456789abcdef0123456789abcdef' })
    }
    if (url.pathname.endsWith('/plugin/fnos/auth-result')) return jsonResponse({ ok: false })
    if (url.pathname.endsWith('/plugin/fnos/file') && method === 'POST') {
      const { path } = JSON.parse(init.body || '{}')
      fileRequests.push({ path, url: url.pathname, csrf: headers.get('x-kimicode-csrf'), credentials: init.credentials })
      if (fetchFile) return fetchFile(path, url, init)
      return { ok: true, status: 200, blob: async () => new Blob([`data:${path}`], { type: 'application/octet-stream' }) }
    }
    if (url.pathname.endsWith('/api/csrf')) return jsonResponse({ token: 'batch-csrf', expires_in: 1800 })
    if (url.pathname.includes('manifest.json')) return jsonResponse({ id: 'fnos', name: '飞牛适配增强', version: '0.4.0' })
    return jsonResponse({ code: 0, data: { items: [] } })
  }

  const nativeState = { pickCalls: 0, paths }
  const bridge = {
    callHandler(method) {
      if (method === 'getAppMessage') return Promise.resolve(wrapBridge({ appApi: 'v1.2' }))
      if (method === 'pickUserFile') {
        nativeState.pickCalls++
        return Promise.resolve(wrapBridge({ code: 0, msg: '', data: nativeState.paths }))
      }
      return Promise.resolve(null)
    },
  }

  class FakeDataTransfer {
    constructor() {
      const files = []
      this.items = { add: file => { files.push(file) } }
      this.files = files
    }
  }

  const sandbox = {
    console: { warn() {}, info() {}, error() {}, log() {} },
    Date: ClockDate,
    setTimeout: setTimeoutFn,
    clearTimeout: clearTimer,
    setInterval: setIntervalFn,
    clearInterval: clearTimer,
    document,
    navigator: { userAgent },
    location: locationObj,
    history: { state: null, replaceState() {} },
    localStorage: storage,
    sessionStorage: storage,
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
    MutationObserver: class { observe() {} disconnect() {} },
    Option: class extends FakeElement { constructor(text, value) { super('option'); this.textContent = text; this.value = value } },
    WebSocket: class { addEventListener() {} removeEventListener() {} close() {} },
    XMLHttpRequest: class { open() {} send() {} setRequestHeader() {} addEventListener() {} },
    flutter_inappwebview: bridge,
    fetch: rawFetch,
    open(url) {
      const popup = {
        closed: false,
        document: { title: '' },
        location: { href: String(url || ''), replace(u) { popup.location.href = String(u) } },
        close() { popup.closed = true },
      }
      popups.push(popup)
      return popup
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
      for (const item of [...(windowListeners.get(event.type) || [])]) {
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

  vm.createContext(sandbox)
  vm.runInContext(CLIENT_SOURCE, sandbox, { filename: 'client.js' })
  await flush()
  await advance(20)

  function clickNas() {
    const btn = document.querySelector('.fnos-nas-button')
    assert.ok(btn, 'NAS menu entry rendered')
    btn.dispatchEvent(new FakeEvent('click'))
    return btn
  }

  return {
    document,
    input,
    inputUploads,
    fileRequests,
    clickNas,
    advance,
    flush,
    changeCount: () => changeEvents,
    notices: () => document.querySelectorAll('.fnos-notice').map(n => ({ text: n.textContent, tone: n.dataset.tone })),
    progressNotice: () => document.querySelectorAll('.fnos-notice').find(n => n.dataset.tone === 'progress') || null,
    announcer: () => document.querySelector('.fnos-announcer')?.textContent || '',
    nasLabel: () => document.querySelector('.fnos-nas-button .am-name')?.textContent || '',
    nativeState,
    popups,
    now: () => now,
    emitWindowMessage(data, source) {
      sandbox.dispatchEvent(new FakeEvent('message', { origin: ORIGIN, data, source }))
    },
    nasButton: () => document.querySelector('.fnos-nas-button'),
    setLoadingOverlay(on) {
      let overlay = document.querySelector('.gload')
      if (on && !overlay) {
        overlay = new FakeElement('div')
        overlay.className = 'gload'
        document.body.appendChild(overlay)
      } else if (!on) overlay?.remove()
    },
  }
}

test('同批同路径只上传一次、异目录同名文件均保留且路径原样传递', async () => {
  const p1 = '/vol1/甲目录/同名 文件.txt'
  const p2 = '/vol1/乙目录/同名 文件.txt'
  const env = await createBatchEnv({ paths: [p1, p2, p1, p2] })
  env.clickNas()
  await env.advance(500)

  assert.deepEqual(env.fileRequests.map(r => r.path), [p1, p2], '按原始完整路径判重并保持首次出现顺序')
  assert.deepEqual(env.inputUploads.map(f => f.name), ['同名 文件.txt', '同名 文件.txt'], '不同目录同名文件均进入原生附件')
  assert.ok(env.fileRequests.every(r => r.csrf === 'batch-csrf' && r.credentials === 'same-origin'))
  assert.ok(env.fileRequests.every(r => r.url === '/app/kimicode/api/plugin/fnos/file'))
  assert.equal(env.progressNotice(), null, '完成后进度提示被最终结果替换')
  assert.ok(env.notices().some(n => n.tone === 'success' && n.text.includes('2 个文件')))
  assert.equal(env.nasLabel(), '从飞牛选择')
})

test('上传中展示进度、计数与无障碍播报；关闭进度提示后中途不再弹出打扰', async () => {
  const first = deferred()
  const second = deferred()
  let activeFetches = 0
  let maxActive = 0
  const paths = ['/vol1/private/a.bin', '/vol1/private/b.bin', '/vol1/private/c.bin']
  const env = await createBatchEnv({
    paths,
    fetchFile: (path) => {
      activeFetches++
      maxActive = Math.max(maxActive, activeFetches)
      const gate = path.endsWith('/a.bin') ? first.promise : path.endsWith('/b.bin') ? second.promise : null
      const done = () => {
        activeFetches--
        return { ok: true, status: 200, blob: async () => new Blob(['x'], { type: 'application/octet-stream' }) }
      }
      return gate ? gate.then(done) : Promise.resolve(done())
    },
  })

  env.clickNas()
  await env.flush()
  assert.ok(env.progressNotice(), '批次开始立即显示非阻断进度提示')
  assert.match(env.progressNotice().textContent, /正在添加 NAS 附件 0\/3.*a\.bin/)
  assert.equal(env.announcer(), env.progressNotice().textContent)
  assert.equal(env.nasLabel(), '添加中 0/3')

  first.resolve(null)
  await env.flush()
  await env.advance(200)
  assert.match(env.progressNotice().textContent, /1\/3.*b\.bin/)
  assert.match(env.nasLabel(), /添加中 1\/3/)
  assert.equal(env.inputUploads.length, 1)

  // 用户手动关掉进度 toast：后续进度只更新菜单和无障碍区，不反复弹窗。
  env.progressNotice().querySelector('.fnos-notice-close').click()
  assert.equal(env.progressNotice(), null)
  second.resolve(null)
  await env.advance(300)
  assert.equal(env.progressNotice(), null, '用户关闭进度提示后不在中途重新弹出')
  assert.equal(env.inputUploads.length, 3)
  assert.equal(maxActive, 1, '串行交给原生上传，避免并发争用 input.files')
  assert.ok(env.notices().some(n => n.tone === 'success' && n.text.includes('3 个文件')))
  assert.equal(env.nasLabel(), '从飞牛选择')
  assert.ok(!env.announcer().includes('/vol1/private/'), '播报区不暴露完整 NAS 路径')
})

test('部分失败按可读原因汇总、只展示文件名且计数准确', async () => {
  const env = await createBatchEnv({
    paths: [
      '/vol1/secret/ok.pdf',
      '/vol1/secret/big.pdf',
      '/vol1/secret/denied.pdf',
      '/vol1/secret/missing.pdf',
      '/vol1/secret/network.pdf',
    ],
    fetchFile: path => {
      if (path.endsWith('/ok.pdf')) return { ok: true, status: 200, blob: async () => ({ size: 16 * MIB, type: 'application/pdf' }) }
      if (path.endsWith('/big.pdf')) return { ok: false, status: 413, json: async () => ({ error: 'NAS 文件超过 16 MiB 大小上限：/vol1/secret/big.pdf' }) }
      if (path.endsWith('/denied.pdf')) return { ok: false, status: 403, json: async () => ({ error: '无权限读取 /vol1/secret/denied.pdf' }) }
      if (path.endsWith('/missing.pdf')) return { ok: false, status: 404, json: async () => ({ error: '静态资源不存在' }) }
      return Promise.reject(new TypeError('fetch failed /vol1/secret/network.pdf'))
    },
  })
  env.clickNas()
  await env.advance(1000)

  const last = env.notices().at(-1)
  assert.ok(last)
  assert.equal(last.tone, 'info', '有文件成功时部分失败不用整批失败样式')
  assert.match(last.text, /已添加 1 个文件；4 个未添加/)
  assert.match(last.text, /big\.pdf：超过 16 MiB 大小上限/)
  assert.match(last.text, /denied\.pdf：无读取权限或授权已失效/)
  assert.match(last.text, /等 4 项/)
  assert.deepEqual(env.inputUploads.map(f => f.name), ['ok.pdf'], '恰好 16 MiB 文件不被前端误拒并交给原生上传')
  assert.ok(!last.text.includes('/vol1/') && !env.announcer().includes('/vol1/'), '提示与播报不包含目录路径或后端原始错误')
})

test('客户端拦截超过 16 MiB 响应，不写入原生 input；单文件失败给出明确原因', async () => {
  const env = await createBatchEnv({
    paths: ['/vol1/media/huge.mp4'],
    fetchFile: () => ({ ok: true, status: 200, blob: async () => ({ size: 16 * MIB + 1, type: 'video/mp4' }) }),
  })
  env.clickNas()
  await env.advance(500)

  assert.equal(env.inputUploads.length, 0)
  assert.equal(env.changeCount(), 0)
  const last = env.notices().at(-1)
  assert.equal(last.tone, 'error')
  assert.equal(last.text, 'huge.mp4：超过 16 MiB 大小上限')
})

test('单次上限在去重后计算，重复路径不占名额且超出数量单独计准', async () => {
  const uniquePaths = Array.from({ length: 23 }, (_, i) => `/vol1/docs/f${i}.txt`)
  const raw = [uniquePaths[0], uniquePaths[1], ...uniquePaths, uniquePaths[0]]
  const env = await createBatchEnv({ paths: raw })
  env.clickNas()
  await env.advance(1000)

  const expected = uniquePaths.slice(0, 20)
  assert.deepEqual(env.fileRequests.map(r => r.path), expected)
  assert.equal(env.inputUploads.length, 20)
  const last = env.notices().at(-1)
  assert.equal(last.tone, 'info')
  assert.match(last.text, /已添加 20 个文件；3 个未添加（3 个超出单次 20 个上限）/)
})

test('上传进行中重复触发选择被忽略，结束后可再次选择', async () => {
  const gate = deferred()
  let release = false
  const env = await createBatchEnv({
    paths: ['/vol1/docs/a.txt'],
    fetchFile: () => {
      if (!release) return gate.promise.then(() => ({ ok: true, status: 200, blob: async () => new Blob(['x']) }))
      return { ok: true, status: 200, blob: async () => new Blob(['x']) }
    },
  })
  env.clickNas()
  await env.advance(50)
  assert.equal(env.nativeState.pickCalls, 1)
  assert.equal(env.fileRequests.length, 1)
  assert.equal(env.nasButton().disabled, true)

  env.clickNas()
  await env.advance(100)
  assert.equal(env.nativeState.pickCalls, 1, '上传中不能再次打开选择器')
  assert.equal(env.fileRequests.length, 1)

  release = true
  gate.resolve()
  await env.advance(200)
  assert.equal(env.nasButton().disabled, false)
  assert.equal(env.inputUploads.length, 1)

  env.clickNas()
  await env.advance(200)
  assert.equal(env.nativeState.pickCalls, 2, '忙状态释放后可重新选择')
  assert.equal(env.inputUploads.length, 2)
})

test('会话未就绪时停止后续读取、把未继续文件计入总数，恢复后可重试', async () => {
  const paths = ['/vol1/docs/a.txt', '/vol1/docs/b.txt', '/vol1/docs/c.txt', '/vol1/docs/d.txt']
  const env = await createBatchEnv({ paths })
  env.setLoadingOverlay(true)
  env.clickNas()
  await env.advance(31_000)

  assert.equal(env.fileRequests.length, 1, '首个文件确认输入框未就绪后不再拉取剩余文件')
  const failedNotice = env.notices().at(-1)
  assert.match(failedNotice.text, /4 个未添加/)
  assert.match(failedNotice.text, /3 个因会话未就绪未继续/)
  assert.ok(!failedNotice.text.includes('/vol1/docs/'))
  assert.equal(env.nasButton().disabled, false)

  env.setLoadingOverlay(false)
  env.clickNas()
  await env.advance(500)
  assert.equal(env.inputUploads.length, 4)
  assert.ok(env.notices().some(n => n.tone === 'success' && n.text.includes('4 个文件')))
})

test('LAN 批次请求走窄接口、不携带管理 CSRF 且不改动后端路径', async () => {
  const outside = '/vol1/外部共享/一次性 授权.txt'
  const env = await createBatchEnv({
    isLan: true,
    userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/130.0.0.0',
  })
  env.clickNas()
  await env.advance(100)
  const popup = env.popups.at(-1)
  assert.ok(popup && !popup.closed, 'LAN 浏览器环境打开网页选择弹窗')
  const state = new URL(popup.location.href).searchParams.get('state')
  assert.ok(state)
  env.emitWindowMessage({
    type: 'kimicode:fnos-pick-result',
    state,
    ts: env.now(),
    result: { status: 'success', appName: 'kimicode', method: 'pickUserFile', path: [outside, outside] },
  }, popup)
  await env.advance(500)

  assert.equal(env.fileRequests.length, 1)
  assert.equal(env.fileRequests[0].path, outside)
  assert.equal(env.fileRequests[0].url, '/app/kimicode/web/api/plugin/fnos/file')
  assert.equal(env.fileRequests[0].csrf, null)
})
