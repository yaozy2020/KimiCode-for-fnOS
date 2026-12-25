import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

const CLIENT_SOURCE = readFileSync(new URL('../public/plugins/fnos/client.js', import.meta.url), 'utf8')
const SOURCE = readFileSync(new URL('../public/plugins/fnos/projects.js', import.meta.url), 'utf8')
const ORIGIN = 'https://nas.example:5666'
const INSTANCE = 'inst-current-1'

function kebab(value) {
  return String(value).replace(/[A-Z]/g, ch => '-' + ch.toLowerCase())
}

function matchesSimple(el, simple) {
  if (!el || el.nodeType === 3) return false
  const tokens = simple.match(/\.[A-Za-z0-9_-]+|\[[^\]]+\]|[A-Za-z0-9_-]+|\*/g) || []
  for (const token of tokens) {
    if (token === '*') continue
    if (token.startsWith('.')) {
      if (!el.className.split(/\s+/).includes(token.slice(1))) return false
    } else if (token.startsWith('[')) {
      const body = token.slice(1, -1)
      const eq = body.indexOf('=')
      if (eq === -1) {
        const name = body.trim()
        const present = el.attributes.has(name) || (name.startsWith('data-') && Object.prototype.hasOwnProperty.call(el.dataset, toCamel(name.slice(5))) && el.dataset[toCamel(name.slice(5))] !== undefined)
        if (!present) return false
      } else {
        const name = body.slice(0, eq).trim()
        const want = body.slice(eq + 1).trim().replace(/^["']|["']$/g, '')
        if (el.getAttribute(name) !== want) return false
      }
    } else if (el.tagName !== token.toLowerCase()) {
      return false
    }
  }
  return true
}

function toCamel(value) {
  return value.replace(/-([a-z])/g, (_, ch) => ch.toUpperCase())
}

function matchesSelector(el, selector) {
  if (selector.includes(':scope')) return false
  return selector.split(',').some(part => {
    const chain = part.trim().split(/\s+/).filter(Boolean)
    if (!chain.length || !matchesSimple(el, chain[chain.length - 1])) return false
    let ancestor = el.parentNode
    for (let i = chain.length - 2; i >= 0; i--) {
      while (ancestor && !matchesSimple(ancestor, chain[i])) ancestor = ancestor.parentNode
      if (!ancestor) return false
      ancestor = ancestor.parentNode
    }
    return true
  })
}

function makeTextNode(text, ownerDocument) {
  return {
    nodeType: 3,
    textContent: String(text),
    parentNode: null,
    ownerDocument,
    children: [],
    className: '',
    tagName: '',
    dataset: {},
    attributes: new Map(),
    getAttribute: () => null,
  }
}

class El {
  constructor(tagName, ownerDocument, namespaceURI = null) {
    this.tagName = String(tagName).toLowerCase()
    this.ownerDocument = ownerDocument
    this.namespaceURI = namespaceURI
    this.children = []
    this.parentNode = null
    this.attributes = new Map()
    this.listeners = new Map()
    this.className = ''
    this.id = ''
    this.type = ''
    this.value = ''
    this.disabled = false
    this.hidden = false
    this.open = false
    this.tabIndex = 0
    this.style = {}
    this._text = ''
    const store = {}
    this.dataset = new Proxy(store, {
      set: (target, prop, value) => {
        target[prop] = String(value)
        this.attributes.set('data-' + kebab(prop), String(value))
        return true
      },
      get: (target, prop) => {
        if (prop in target) return target[prop]
        const attr = 'data-' + kebab(String(prop))
        return this.attributes.get(attr)
      },
      has: (target, prop) => prop in target || this.attributes.has('data-' + kebab(String(prop))),
    })
  }

  get classList() {
    const el = this
    const read = () => new Set(el.className.split(/\s+/).filter(Boolean))
    const write = set => { el.className = [...set].join(' ') }
    return {
      add: (...names) => { const set = read(); names.forEach(n => set.add(n)); write(set) },
      remove: (...names) => { const set = read(); names.forEach(n => set.delete(n)); write(set) },
      contains: name => read().has(name),
      toggle: (name, force) => {
        const set = read()
        const next = force ?? !set.has(name)
        if (next) set.add(name); else set.delete(name)
        write(set)
        return next
      },
    }
  }

  get isConnected() {
    let node = this
    while (node.parentNode) node = node.parentNode
    return node === this.ownerDocument?.documentElement
  }

  get nextElementSibling() {
    if (!this.parentNode) return null
    const siblings = this.parentNode.children.filter(node => node.nodeType !== 3)
    return siblings[siblings.indexOf(this) + 1] || null
  }

  get textContent() {
    return this._text + this.children.map(child => child.textContent).join('')
  }

  set textContent(value) {
    this._text = String(value ?? '')
    for (const child of this.children) child.parentNode = null
    this.children = []
  }

  setAttribute(name, value) {
    this.attributes.set(name, String(value))
    if (name === 'class') this.className = String(value)
    if (name === 'content') this.content = String(value)
    if (name.startsWith('data-')) this.dataset[toCamel(name.slice(5))] = String(value)
  }

  getAttribute(name) {
    if (name === 'class') return this.className || null
    if (name === 'name' && this.attributes.has('name')) return this.attributes.get(name)
    return this.attributes.has(name) ? this.attributes.get(name) : null
  }

  hasAttribute(name) { return this.attributes.has(name) }

  removeAttribute(name) {
    this.attributes.delete(name)
    if (name.startsWith('data-')) delete this.dataset[toCamel(name.slice(5))]
  }

  _adopt(node) {
    const child = node && node.nodeType === 3 ? node : node
    if (typeof child === 'string') return makeTextNode(child, this.ownerDocument)
    return child
  }

  append(...nodes) {
    for (const raw of nodes) {
      if (raw === null || raw === undefined) continue
      const node = this._adopt(raw)
      node.parentNode?.removeChild(node)
      node.parentNode = this
      this.children.push(node)
    }
  }

  appendChild(node) { this.append(node); return node }

  prepend(...nodes) {
    for (const raw of [...nodes].reverse()) {
      if (raw === null || raw === undefined) continue
      const node = this._adopt(raw)
      node.parentNode?.removeChild(node)
      node.parentNode = this
      this.children.unshift(node)
    }
  }

  add(node) { this.append(node) }

  removeChild(node) {
    const index = this.children.indexOf(node)
    if (index !== -1) this.children.splice(index, 1)
    node.parentNode = null
    return node
  }

  remove() { this.parentNode?.removeChild(this) }

  replaceWith(node) {
    if (!this.parentNode) return
    const parent = this.parentNode
    const index = parent.children.indexOf(this)
    node.parentNode?.removeChild(node)
    parent.children.splice(index, 1, node)
    node.parentNode = parent
    this.parentNode = null
  }

  after(node) {
    if (!this.parentNode) return
    node.parentNode?.removeChild(node)
    node.parentNode = this.parentNode
    const index = this.parentNode.children.indexOf(this)
    this.parentNode.children.splice(index + 1, 0, node)
  }

  before(node) {
    if (!this.parentNode) return
    node.parentNode?.removeChild(node)
    node.parentNode = this.parentNode
    const index = this.parentNode.children.indexOf(this)
    this.parentNode.children.splice(index, 0, node)
  }

  replaceChildren(...nodes) {
    this.textContent = ''
    this.append(...nodes)
  }

  contains(node) {
    for (let cur = node; cur; cur = cur.parentNode) if (cur === this) return true
    return false
  }

  closest(selector) {
    for (let node = this; node; node = node.parentNode) {
      if (node.nodeType !== 3 && matchesSelector(node, selector)) return node
    }
    return null
  }

  matches(selector) { return matchesSelector(this, selector) }

  getClientRects() { return this.hidden ? [] : [{}] }

  cloneNode(deep = false) {
    const copy = new El(this.tagName, this.ownerDocument, this.namespaceURI)
    copy.className = this.className
    for (const [k, v] of this.attributes) copy.attributes.set(k, v)
    copy.value = this.value
    copy._text = this._text
    if (deep) for (const child of this.children) copy.append(child.cloneNode(true))
    return copy
  }

  querySelectorAll(selector) {
    const out = []
    const walk = node => {
      for (const child of node.children) {
        if (child.nodeType !== 3 && matchesSelector(child, selector)) out.push(child)
        walk(child)
      }
    }
    walk(this)
    return out
  }

  querySelector(selector) { return this.querySelectorAll(selector)[0] || null }

  addEventListener(type, fn, options = {}) {
    if (options && typeof options === 'object' && options.signal?.aborted) return
    const entry = {
      fn,
      capture: options === true || Boolean(options && options.capture),
      once: Boolean(options && options.once),
      signal: options && typeof options === 'object' ? options.signal : null,
    }
    if (!this.listeners.has(type)) this.listeners.set(type, [])
    this.listeners.get(type).push(entry)
  }

  removeEventListener(type, fn) {
    const list = this.listeners.get(type) || []
    this.listeners.set(type, list.filter(entry => entry.fn !== fn))
  }

  dispatchEvent(event) {
    event.target ??= this
    event.defaultPrevented ??= false
    event.preventDefault ??= () => { event.defaultPrevented = true }
    event.stopImmediatePropagation ??= () => { event.immediateStopped = true; event.propagationStopped = true }
    event.stopPropagation ??= () => { event.propagationStopped = true }
    const path = []
    for (let node = this; node; node = node.parentNode) path.push(node)
    const invoke = (target, capture) => {
      const list = [...(target.listeners.get(event.type) || [])]
      if (!capture && target['on' + event.type]) list.push({ fn: target['on' + event.type], bubbleProp: true })
      for (const entry of list) {
        if (capture !== Boolean(entry.capture)) continue
        if (entry.signal?.aborted) continue
        if (event.immediateStopped) return
        entry.fn.call(target, event)
        if (entry.once) target.removeEventListener(event.type, entry.fn)
      }
    }
    for (let i = path.length - 1; i >= 0; i--) {
      invoke(path[i], true)
      if (event.immediateStopped || event.propagationStopped) return !event.defaultPrevented
    }
    for (let i = 0; i < path.length; i++) {
      invoke(path[i], false)
      if (event.immediateStopped || event.propagationStopped) return !event.defaultPrevented
    }
    return !event.defaultPrevented
  }

  click() {
    if (this.disabled) return
    this.dispatchEvent({ type: 'click' })
  }
}

function createStorage() {
  const map = new Map()
  return {
    getItem: key => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => { map.set(String(key), String(value)) },
    removeItem: key => { map.delete(key) },
    clear: () => map.clear(),
  }
}

function buildPanel(doc) {
  const panel = doc.createElement('div')
  panel.className = 'we-panel'
  const source = doc.createElement('div')
  source.className = 'we-source-select'
  source.textContent = '本地设备'
  const header = doc.createElement('div')
  header.className = 'we-dirs-head'
  const list = doc.createElement('div')
  list.className = 'we-dir-list'
  const add = doc.createElement('button')
  add.type = 'button'
  add.className = 'we-add-directory'
  const foot = doc.createElement('div')
  foot.className = 'ui-dialog__foot'
  const submit = doc.createElement('button')
  submit.type = 'button'
  submit.className = 'ui-button ui-button--primary'
  submit.textContent = '创建'
  foot.append(submit)
  const name = doc.createElement('input')
  name.type = 'text'
  panel.append(name, source, header, list, add, foot)
  return { panel, name, source, header, list, add, submit }
}

function addDirRows(harness, dirs) {
  const { doc, panelState } = harness
  for (const dir of dirs) {
    if (harness.paths().includes(dir)) continue
    const row = doc.createElement('div')
    row.className = 'we-dir-row'
    row.dataset.dirKey = dir
    const copy = doc.createElement('div')
    copy.className = 'we-dir-copy'
    row.append(copy)
    panelState.list.append(row)
  }
}

class FakeEvent {
  constructor(type, init = {}) {
    this.type = type
    Object.assign(this, init)
  }
  preventDefault() { this.defaultPrevented = true }
  stopPropagation() { this.propagationStopped = true }
  stopImmediatePropagation() { this.immediateStopped = true; this.propagationStopped = true }
}

function createHarness(options = {}) {
  const observers = []
  const windowListeners = new Map()
  const timers = new Set()
  const doc = {
    head: new El('head'),
    body: new El('body'),
    documentElement: new El('html'),
    createElement: tag => new El(tag, doc),
    createElementNS: (_ns, tag) => new El(tag, doc),
    createTextNode: text => makeTextNode(text, doc),
  }
  doc.head.ownerDocument = doc
  doc.body.ownerDocument = doc
  doc.documentElement.ownerDocument = doc
  doc.documentElement.append(doc.head, doc.body)
  doc.addEventListener = doc.documentElement.addEventListener.bind(doc.documentElement)
  doc.removeEventListener = doc.documentElement.removeEventListener.bind(doc.documentElement)
  doc.dispatchEvent = doc.documentElement.dispatchEvent.bind(doc.documentElement)
  const meta = (name, content) => {
    const node = new El('meta', doc)
    node.setAttribute('name', name)
    node.setAttribute('content', content)
    doc.head.append(node)
    return node
  }
  if (options.entry !== null) meta('fnos-entry', options.entry || 'gateway')
  if (options.instance !== null) meta('fnos-instance', options.instance || INSTANCE)
  meta('kimi-csrf', 'test-csrf')
  doc.querySelector = selector => doc.documentElement.querySelector(selector)
  doc.querySelectorAll = selector => doc.documentElement.querySelectorAll(selector)

  const popups = []
  const apiCalls = []
  const projects = options.panels || [{ path: '/vol1/auth', authorized: true, writable: true }]
  class OptionEl extends El {
    constructor(text, value) {
      super('option', doc)
      this.textContent = text
      this.value = value
    }
  }

  const jsonResponse = (data, status = 200) => ({ ok: status >= 200 && status < 300, status, json: async () => data })
  const trackTimer = (fn, ms, interval = false) => {
    const id = interval ? setInterval(fn, ms) : setTimeout(fn, ms)
    if (interval) id.unref?.()
    timers.add(id)
    return id
  }
  const clearTracked = id => {
    clearTimeout(id)
    clearInterval(id)
    timers.delete(id)
  }

  const localStorage = createStorage()
  const sessionStorage = createStorage()
  if (options.draft) sessionStorage.setItem('kimicode.fnos-project-resume', JSON.stringify(options.draft))

  const locationObj = {
    href: ORIGIN + '/app/kimicode/web/',
    origin: ORIGIN,
    host: 'nas.example:5666',
    hostname: 'nas.example',
    port: '5666',
    protocol: 'https:',
    pathname: '/app/kimicode/web/',
    search: '',
    replace(url) { this.href = String(url) },
    reload() {},
  }

  const rawFetch = async (input, init = {}) => {
    const url = String(input instanceof URL ? input.href : (typeof input === 'string' ? input : input.url))
    const method = String(init.method || 'GET').toUpperCase()
    apiCalls.push({ url, method, body: init.body })
    if (options.fetch) {
      const custom = await options.fetch(url, { ...init, method })
      if (custom !== undefined) return custom
    }
    if (url.includes('/api/csrf')) return jsonResponse({ token: 'test-csrf', expires_in: 1800 })
    if (url.includes('/api/plugin/fnos/state')) return jsonResponse({ authorized: true, paths: ['/vol1/auth'], instance: INSTANCE })
    if (url.includes('/api/status')) return jsonResponse({ projects: structuredClone(projects) })
    if (url.includes('/api/plugin/fnos/projects') && method === 'POST') {
      if (options.projectsPost) return options.projectsPost({ url, method, body: init.body })
      return { ok: true, status: 204, json: async () => ({}) }
    }
    if (url.includes('manifest.json')) return jsonResponse({ id: 'fnos', name: '飞牛适配增强', version: '0.7.0' })
    if (url.includes('/api/v1/workspaces')) return jsonResponse({ code: 0, data: { items: [] } })
    return jsonResponse({ ok: true })
  }

  class FakeWebSocket {
    constructor() { this.readyState = 0 }
    addEventListener() {}
    removeEventListener() {}
    close() { this.readyState = 3 }
  }

  class FakeXMLHttpRequest {
    open() {}
    send() {}
    setRequestHeader() {}
    addEventListener() {}
    removeEventListener() {}
  }

  const sandbox = {
    console,
    document: doc,
    location: locationObj,
    history: { state: null, replaceState() {} },
    navigator: { userAgent: 'Mozilla/5.0' },
    localStorage,
    sessionStorage,
    crypto,
    Headers,
    Request,
    URL,
    URLSearchParams,
    AbortController,
    AbortSignal,
    Event: FakeEvent,
    KeyboardEvent: FakeEvent,
    Element: El,
    Option: OptionEl,
    WebSocket: FakeWebSocket,
    XMLHttpRequest: FakeXMLHttpRequest,
    CSS: { escape: value => String(value).replace(/"/g, '\\"') },
    MutationObserver: class {
      constructor(cb) { this.cb = cb; this.disconnected = false; observers.push(this) }
      observe() {}
      disconnect() { this.disconnected = true }
    },
    setTimeout: (fn, ms, ...args) => trackTimer(() => fn(...args), ms, false),
    clearTimeout: clearTracked,
    setInterval: (fn, ms, ...args) => trackTimer(() => fn(...args), ms, true),
    clearInterval: clearTracked,
    fetch: rawFetch,
    confirm: () => (typeof options.confirm === 'function' ? options.confirm() : Boolean(options.confirm)),
    open(url) {
      if (options.blockPopup) return null
      const popup = {
        closed: false,
        url: String(url),
        close() { this.closed = true },
      }
      popups.push(popup)
      return popup
    },
    addEventListener(type, fn, opts) {
      if (opts && typeof opts === 'object' && opts.signal?.aborted) return
      if (!windowListeners.has(type)) windowListeners.set(type, new Set())
      windowListeners.get(type).add({ fn, once: Boolean(opts && typeof opts === 'object' && opts.once) })
    },
    removeEventListener(type, fn) {
      const set = windowListeners.get(type)
      if (!set) return
      for (const item of set) if (item.fn === fn) set.delete(item)
    },
    dispatchEvent(event) {
      event.defaultPrevented ??= false
      event.preventDefault ??= () => { event.defaultPrevented = true }
      for (const item of [...(windowListeners.get(event.type) || [])]) {
        item.fn(event)
        if (item.once) sandbox.removeEventListener(event.type, item.fn)
      }
      return !event.defaultPrevented
    },
  }
  sandbox.window = sandbox
  sandbox.self = sandbox
  sandbox.globalThis = sandbox
  sandbox.parent = sandbox

  vm.createContext(sandbox)
  try {
    vm.runInContext(CLIENT_SOURCE, sandbox, { filename: 'client.js' })
  } catch (error) {
    for (const id of timers) clearTracked(id)
    throw error
  }

  const bridge = sandbox.kimiFnosProjects
  if (bridge && !options.noBridgeWrap) {
    bridge.notifications = []
    bridge.pickCalls = []
    bridge.prepareCalls = []
    bridge.statusCalls = 0
    const realPick = bridge.pickDirectories
    const realPrepare = bridge.prepareProject
    const realPanelDirectories = bridge.panelDirectories
    const realNotify = bridge.notify
    bridge.pickDirectories = (path, signal) => {
      bridge.pickCalls.push({ path, signal })
      return realPick(path, signal)
    }
    bridge.prepareProject = (draft, picked, renewed, progress) => {
      bridge.prepareCalls.push({ draft: structuredClone(draft), picked: [...picked], renewed: [...renewed] })
      return realPrepare(draft, picked, renewed, progress)
    }
    bridge.panelDirectories = () => {
      bridge.statusCalls++
      return realPanelDirectories()
    }
    bridge.notify = (message, ...rest) => {
      bridge.notifications.push(message)
      return realNotify(message, ...rest)
    }
  }

  try {
    vm.runInContext(SOURCE, sandbox, { filename: 'projects.js' })
  } catch (error) {
    for (const id of timers) clearTracked(id)
    throw error
  }

  const panelState = options.noPanel ? null : buildPanel(doc)
  const harness = {
    windowObj: sandbox, doc, bridge, popups, observers, panelState, projects, apiCalls,
    confirmResult: Boolean(options.confirm),
    get panel() { return panelState?.panel },
    paths: () => (panelState ? panelState.list.querySelectorAll('.we-dir-row[data-dir-key]').map(row => row.dataset.dirKey) : []),
    listenerCount: type => windowListeners.get(type)?.size || 0,
    flushObservers() {
      for (const observer of observers) if (!observer.disconnected) observer.cb([], observer)
    },
    async settle(ms = 0) {
      for (let i = 0; i < 5; i++) await new Promise(resolve => setImmediate(resolve))
      if (ms) await new Promise(resolve => setTimeout(resolve, ms))
      for (let i = 0; i < 5; i++) await new Promise(resolve => setImmediate(resolve))
    },
    async waitFor(predicate, label = 'condition', timeoutMs = 3000) {
      const start = Date.now()
      while (Date.now() - start < timeoutMs) {
        harness.flushObservers()
        if (predicate()) return
        await harness.settle(15)
      }
      throw new Error('Timed out waiting for ' + label)
    },
    emitCallback(popup, data, overrides = {}) {
      const parsed = popup?.url ? new URL(popup.url) : null
      const method = parsed?.pathname.endsWith('authorize-shared-file') ? 'authorizeSharedFile' : 'pickSharedFile'
      windowObjDispatch(sandbox, {
        type: 'message',
        origin: ORIGIN,
        source: popup,
        data: {
          type: 'fnos-workspace-picker',
          method,
          state: parsed?.searchParams.get('state'),
          appName: 'kimicode',
          ...data,
        },
        ...overrides,
      })
    },
    cleanup() {
      for (const popup of popups) popup.closed = true
      for (const id of timers) clearTracked(id)
      for (const observer of observers) observer.disconnect()
    },
  }

  if (panelState) {
    doc.body.append(panelState.panel)
    panelState.add.addEventListener('click', () => {
      const pickerApi = sandbox.kimiFnosProjects?.directoryPicker
      if (!pickerApi) return
      const result = pickerApi.showOpenDialog({ properties: ['openDirectory'] })
      addDirRows(harness, result.filePaths || [])
      if (!panelState.name.value && result.filePaths?.length) {
        panelState.name.value = result.filePaths[0].split('/').pop()
      }
    })
    panelState.submit.addEventListener('click', () => {
      if (options.onUpstreamSubmit) options.onUpstreamSubmit(harness)
      else {
        harness.upstreamSubmits = (harness.upstreamSubmits || 0) + 1
        panelState.panel.remove()
      }
    })
  }

  return harness
}

function windowObjDispatch(windowObj, event) {
  windowObj.dispatchEvent(event)
}

function pickerOf(harness) {
  const root = harness.panel.querySelector('.fnos-project-picker')
  assert.ok(root, 'project picker attached')
  const alerts = root.querySelectorAll('[role=alert]')
  const statuses = root.querySelectorAll('[role=status]')
  const buttons = [...root.querySelectorAll('button')]
  return {
    root,
    select: root.querySelector('select'),
    addButton: buttons.find(b => b.textContent === '从飞牛新增授权'),
    cancelButton: buttons.find(b => b.textContent === '取消选择'),
    error: alerts[0],
    progress: statuses[0],
  }
}

function makeRow(doc, dir) {
  const row = doc.createElement('div')
  row.className = 'we-dir-row'
  row.dataset.dirKey = dir
  row.append(doc.createElement('div'))
  row.children[0].className = 'we-dir-copy'
  return row
}

test('LAN 入口保持只读：真实 client.js 不暴露目录桥，projects.js 不挂载授权 UI、不请求管理接口', async t => {
  const h = createHarness({ entry: 'lan' })
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle(20)
  assert.equal(h.windowObj.kimiFnosProjects, undefined)
  assert.equal(h.panel.querySelector('.fnos-project-picker'), null)
  assert.ok(h.apiCalls.every(call => !call.url.includes('/app/kimicode/api/')), 'LAN must not call management API')
})

test('目录选择所有权在 client.js：弹窗期间 projects.js 不替换 window.open、不叠加 message 监听', async t => {
  const h = createHarness()
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  const openBefore = h.windowObj.open
  ui.addButton.click()
  await h.settle()
  assert.equal(h.windowObj.open, openBefore, 'window.open must stay untouched while popup is open')
  assert.equal(h.listenerCount('message'), 1, 'only client.js owns the picker message listener')
  const popup = h.popups[0]
  h.emitCallback(popup, { status: 'success', path: JSON.stringify(['/vol1/owned', '/vol1/owned']) })
  await h.waitFor(() => h.paths().includes('/vol1/owned'), 'real bridge result appended')
  await h.settle()
  assert.equal(h.paths().filter(p => p === '/vol1/owned').length, 1)
  assert.equal(h.listenerCount('message'), 0, 'message listener cleaned after success')
  assert.equal(h.windowObj.open, openBefore)
  assert.equal(ui.error.textContent, '')
})

test('取消回调（status=cancel 带 access_denied）给中性提示、不亮红错并保留输入', async t => {
  const h = createHarness()
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  h.panelState.name.value = '保留的项目名'
  ui.addButton.click()
  await h.settle()
  assert.equal(h.popups.length, 1)
  const popup = h.popups[0]
  h.emitCallback(popup, { status: 'cancel', error: 'access_denied' })
  await h.waitFor(() => !ui.addButton.disabled, 'pick settled')
  await h.settle(20)
  assert.equal(ui.error.textContent, '', 'cancel must not write red role=alert error')
  assert.ok(ui.progress.textContent.includes('取消') || ui.progress.textContent.includes('未添加'), 'neutral status shown, got: ' + ui.progress.textContent)
  assert.equal(h.panelState.name.value, '保留的项目名')
  assert.equal(h.popups[0].closed, true)
  assert.equal(h.listenerCount('message'), 0)
  assert.equal(h.upstreamSubmits || 0, 0)
})

test('手动关闭选择窗口后给中性提示而非静默，草稿输入与目录均保留', async t => {
  const h = createHarness()
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  h.panelState.name.value = 'Draft keep'
  ui.addButton.click()
  await h.settle()
  const popup = h.popups[0]
  popup.closed = true
  await h.waitFor(() => !ui.addButton.disabled, 'picker idle after close')
  await h.settle(20)
  assert.equal(ui.error.textContent, '')
  assert.ok(ui.progress.textContent.includes('窗口'), 'closing window must surface neutral status, got: ' + ui.progress.textContent)
  assert.equal(h.panelState.name.value, 'Draft keep')
  assert.equal(h.bridge.pickCalls.length, 1)
  assert.equal(h.listenerCount('message'), 0)
})

test('关窗判空后宽限期内到达的同源同窗口一次性成功回调仍恢复目录；异源/异窗口/错 state 拒收', async t => {
  const h = createHarness()
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  h.panelState.name.value = 'Late project'
  ui.addButton.click()
  await h.settle()
  const popup = h.popups[0]

  h.emitCallback(popup, { status: 'success', path: JSON.stringify(['/vol1/forged-origin']) }, { origin: 'https://evil.example' })
  h.emitCallback(popup, { status: 'success', path: JSON.stringify(['/vol1/forged-source']) }, { source: {} })
  assert.ok(!h.paths().includes('/vol1/forged-origin'))
  assert.ok(!h.paths().includes('/vol1/forged-source'))

  popup.closed = true
  // Poll interval is 200ms; deliver the queued callback after close was noticed, inside the grace period.
  await h.settle(240)
  assert.equal(ui.addButton.disabled, true, 'bridge still within close grace window')
  h.emitCallback(popup, { status: 'success', path: JSON.stringify(['/vol1/fresh-late']) })
  await h.waitFor(() => h.paths().includes('/vol1/fresh-late'), 'late verified directory appended')
  assert.ok(h.paths().includes('/vol1/fresh-late'))
  assert.equal(ui.error.textContent, '')
  assert.equal(h.panelState.name.value, 'Late project')

  // Replay after settle is ignored and cannot duplicate rows.
  h.emitCallback(popup, { status: 'success', path: JSON.stringify(['/vol1/fresh-late']) })
  await h.settle(20)
  assert.equal(h.paths().filter(p => p === '/vol1/fresh-late').length, 1)
  assert.equal(h.listenerCount('message'), 0)

  ui.addButton.click()
  await h.settle(20)
  const popup2 = h.popups[1]
  h.emitCallback(popup2, { state: 'workspace-wrong-state', status: 'success', path: JSON.stringify(['/vol1/evil']) })
  await h.waitFor(() => ui.error.textContent.includes('无法核对'), 'wrong state rejected by client bridge')
  assert.ok(!h.paths().includes('/vol1/evil'))
  await h.waitFor(() => !ui.addButton.disabled, 'idle after wrong state')
})

test('项目授权中途点击取消选择：中止在途选择、提示取消且保留输入并恢复可重试', async t => {
  const h = createHarness()
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  assert.ok(ui.cancelButton, 'cancel button rendered')
  assert.equal(ui.cancelButton.hidden, true)
  h.panelState.name.value = 'Cancel mid-way'
  ui.addButton.click()
  await h.settle(20)
  assert.equal(h.bridge.pickCalls.length, 1)
  assert.equal(ui.cancelButton.hidden, false)
  assert.equal(ui.cancelButton.disabled, false)

  ui.cancelButton.click()
  await h.waitFor(() => !ui.addButton.disabled, 'picker idle after cancel')
  await h.settle(20)
  assert.equal(h.bridge.pickCalls[0].signal.aborted, true)
  assert.equal(ui.cancelButton.hidden, true)
  assert.equal(ui.error.textContent, '')
  assert.ok(ui.progress.textContent.includes('取消'))
  assert.equal(h.panelState.name.value, 'Cancel mid-way')
  assert.equal(h.popups[0].closed, true)
  assert.equal(h.listenerCount('message'), 0)

  ui.addButton.click()
  await h.settle(20)
  assert.equal(h.bridge.pickCalls.length, 2)
  assert.equal(h.popups.length, 2)
})

test('重复点击与处理中提交不重复发起授权/建项目，取消确认与中途改输入均保留草稿并提示', async t => {
  let confirmResult = false
  let releasePost = null
  let postMode = 'ok'
  const h = createHarness({
    confirm: () => confirmResult,
    projectsPost: () => {
      if (postMode === 'hold') return new Promise(resolve => { releasePost = () => resolve({ ok: true, status: 204, json: async () => ({}) }) })
      return Promise.resolve({ ok: true, status: 204, json: async () => ({}) })
    },
    onUpstreamSubmit(harness) { harness.upstreamSubmits = (harness.upstreamSubmits || 0) + 1 },
  })
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  h.panelState.name.value = 'Dup project'
  h.projects.push({ path: '/vol1/auth', authorized: true, writable: true })

  // Real pick adds an unpicked directory so real prepareProject must confirm and POST.
  ui.addButton.click()
  await h.settle()
  h.emitCallback(h.popups[0], { status: 'success', path: JSON.stringify(['/vol1/new-dir']) })
  await h.waitFor(() => h.paths().includes('/vol1/new-dir'), 'initial directory added')
  await h.waitFor(() => !ui.addButton.disabled, 'picker idle')

  // Rapid double-click on add authorization opens only one popup.
  ui.addButton.click()
  ui.addButton.click()
  await h.settle(20)
  assert.equal(h.bridge.pickCalls.length, 2)
  assert.equal(h.popups.length, 2)
  h.popups[1].close()
  await h.waitFor(() => !ui.addButton.disabled, 'second pick done')

  // prepareProject cancelled by user (confirm dismissed -> false): neutral message, no submit.
  h.panelState.submit.click()
  h.panelState.submit.click()
  await h.settle(30)
  assert.equal(h.bridge.prepareCalls.length, 1, 'repeated submit while preparing runs once')
  assert.equal(h.upstreamSubmits || 0, 0)
  assert.equal(ui.error.textContent, '')
  assert.ok(ui.progress.textContent.includes('取消'), 'cancelled prepare gives neutral status')
  assert.equal(h.panelState.name.value, 'Dup project')

  // Draft edited during real in-flight prepare POST: do not submit stale draft.
  confirmResult = true
  postMode = 'hold'
  h.panelState.submit.click()
  await h.waitFor(() => Boolean(releasePost), 'prepare POST started')
  assert.equal(h.bridge.prepareCalls.length, 2)
  h.panelState.name.value = 'Renamed during prepare'
  releasePost()
  await h.settle(40)
  assert.equal(h.upstreamSubmits || 0, 0, 'stale draft must not auto-submit')
  assert.equal(h.panelState.name.value, 'Renamed during prepare')
  assert.equal(ui.error.textContent, '')
  assert.ok(ui.progress.textContent.trim().length > 0)

  // Subsequent clean submit works and reaches upstream handler through real prepareProject.
  postMode = 'ok'
  h.panelState.submit.click()
  await h.waitFor(() => (h.upstreamSubmits || 0) === 1, 'clean submit reaches upstream')
})

test('prepareProject 失败与面板关闭后的延迟结果不丢草稿、不触发已关闭表单提交', async t => {
  let postMode = 'fail'
  let releasePost = null
  const h = createHarness({
    confirm: true,
    projectsPost: () => {
      if (postMode === 'fail') {
        return Promise.resolve({ ok: false, status: 500, json: async () => ({ error: '未能保存授权，请检查控制面板。' }) })
      }
      return new Promise(resolve => { releasePost = () => resolve({ ok: true, status: 204, json: async () => ({}) }) })
    },
  })
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  h.panelState.name.value = 'Keep on error'
  ui.addButton.click()
  await h.settle()
  h.emitCallback(h.popups[0], { status: 'success', path: JSON.stringify(['/vol1/err-dir']) })
  await h.waitFor(() => h.paths().includes('/vol1/err-dir'), 'directory added')

  h.panelState.submit.click()
  await h.waitFor(() => ui.error.textContent.length > 0, 'error alert shown')
  assert.equal(ui.error.textContent, '未能保存授权，请检查控制面板。')
  assert.equal(h.panelState.name.value, 'Keep on error')

  // Close/replace panel while real prepareProject POST is pending.
  postMode = 'hold'
  let detachedClicks = 0
  h.panelState.submit.addEventListener('click', () => { detachedClicks++ })
  h.panelState.submit.click()
  await h.waitFor(() => Boolean(releasePost), 'second prepare POST started')
  assert.equal(h.bridge.prepareCalls.length, 2)
  const newPanel = buildPanel(h.doc)
  h.panelState.panel.replaceWith(newPanel.panel)
  h.flushObservers()
  await h.settle(20)
  releasePost()
  await h.settle(30)
  assert.equal(detachedClicks, 0, 'late callback must not submit a closed/replaced dialog')
})

test('真实 access_denied 错误与弹窗拦截仍走 alert 并保留输入，且不残留 message 监听', async t => {
  const h = createHarness()
  t.after(() => h.cleanup())
  h.flushObservers()
  await h.settle()
  const ui = pickerOf(h)
  h.panelState.name.value = 'Deny project'

  ui.addButton.click()
  await h.settle(20)
  const popup = h.popups[0]
  h.emitCallback(popup, { status: 'error', error: 'access_denied' })
  await h.waitFor(() => ui.error.textContent.includes('飞牛未授予目录权限'), 'access_denied alert')
  await h.waitFor(() => !ui.addButton.disabled, 'idle after access_denied')
  assert.equal(h.panelState.name.value, 'Deny project')

  ui.addButton.click()
  await h.settle(20)
  const popup2 = h.popups[1]
  h.emitCallback(popup2, { state: 'workspace-not-this-attempt', status: 'success', path: JSON.stringify(['/vol1/bad']) })
  await h.waitFor(() => ui.error.textContent.includes('无法核对'), 'wrong state error reported')
  assert.ok(!h.paths().includes('/vol1/bad'))
  await h.waitFor(() => !ui.addButton.disabled, 'idle after wrong state')
  await h.settle(20)
  assert.equal(h.listenerCount('message'), 0, 'no leaked window message listeners')

  h.windowObj.open = () => null
  ui.addButton.click()
  await h.waitFor(() => ui.error.textContent.includes('允许本页面打开'), 'popup blocked alert')
  assert.equal(ui.addButton.disabled, false)
  assert.equal(h.panelState.name.value, 'Deny project')
  assert.equal(h.listenerCount('message'), 0, 'no leaked listeners after popup blocked')
})

test('重启恢复遇到服务未就绪时重试并复用草稿；最终失败保留 sessionStorage 草稿并提示', async t => {
  const calls = []
  let mode = 'flaky'
  const now = Date.now()
  const draft = { name: '恢复项目', dirs: ['/vol1/root', '/vol1/extra'], roots: ['/vol1/root'], instance: 'inst-old', time: now }
  const fetchMock = async (url, init = {}) => {
    if (!String(url).includes('/api/v1/workspaces')) return undefined
    calls.push({ url: String(url), method: init.method || 'GET' })
    if (mode === 'fail-all') return { ok: false, status: 503, json: async () => ({ code: 503 }) }
    if (mode === 'flaky' && calls.filter(c => c.method === 'GET').length <= 2) {
      return { ok: false, status: 503, json: async () => ({ code: 503 }) }
    }
    const method = init.method || 'GET'
    if (method === 'GET') return { ok: true, status: 200, json: async () => ({ code: 0, data: { items: [] } }) }
    if (method === 'POST') return { ok: true, status: 200, json: async () => ({ code: 0, data: { id: 'ws-new-1' } }) }
    return { ok: true, status: 200, json: async () => ({ code: 0, data: {} }) }
  }

  const h = createHarness({ draft, fetch: fetchMock })
  t.after(() => h.cleanup())
  const wsBox = h.doc.createElement('div')
  wsBox.setAttribute('data-ws-id', 'ws-new-1')
  const ghAdd = h.doc.createElement('button')
  ghAdd.className = 'gh-add'
  wsBox.append(ghAdd)
  let opened = 0
  ghAdd.addEventListener('click', () => { opened++ })
  h.doc.body.append(wsBox)

  await h.waitFor(() => opened === 1 || h.bridge.notifications.length > 0, 'resume attempt finished', 10000)
  h.flushObservers()
  await h.settle(50)
  h.flushObservers()
  assert.equal(h.bridge.notifications.length, 0, 'transient resume failures retried without failure toast')
  assert.ok(calls.filter(c => c.method === 'POST').length >= 1)
  assert.equal(opened, 1)

  mode = 'fail-all'
  calls.length = 0
  const h2 = createHarness({ draft: { ...draft, name: '仍未恢复' }, fetch: fetchMock })
  t.after(() => h2.cleanup())
  await h2.waitFor(() => h2.bridge.notifications.length > 0, 'failure notification after retries', 15000)
  const saved = JSON.parse(h2.windowObj.sessionStorage.getItem('kimicode.fnos-project-resume'))
  assert.ok(saved, 'draft saved back to sessionStorage')
  assert.equal(saved.name, '仍未恢复')
  assert.deepEqual(saved.dirs, ['/vol1/root', '/vol1/extra'])
  assert.equal(saved.instance, 'inst-old')
  assert.ok(h2.bridge.notifications[0].includes('草稿') || h2.bridge.notifications[0].includes('保留'))
})
