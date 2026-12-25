import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { registerHooks } from 'node:module'
import { fileURLToPath } from 'node:url'
import { compileScript, compileTemplate, parse } from '@vue/compiler-sfc'
import ts from 'typescript'
import { createRenderer, nextTick } from 'vue'
import { zhCN } from '../src/locales/zh-CN.ts'
import { en } from '../src/locales/en.ts'

const pickerPath = fileURLToPath(new URL('../src/projectPicker.ts', import.meta.url))
const pickerSource = ts.transpileModule(
  readFileSync(pickerPath, 'utf8').replaceAll('import.meta.env.BASE_URL', "'/app/kimicode/'"),
  { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } },
).outputText

// ---------------------------------------------------------------------------
// 纯控制器测试环境
// ---------------------------------------------------------------------------

function makeStorage() {
  const data = new Map()
  return {
    data,
    failSet: false,
    failGet: false,
    getItem(k) { if (this.failGet) throw new Error('denied'); return data.has(k) ? data.get(k) : null },
    setItem(k, v) { if (this.failSet) throw new Error('quota'); data.set(k, String(v)) },
    removeItem(k) { data.delete(k) },
  }
}

function installBrowser({ href = 'http://nas.local/app/kimicode/index.html#authorization', storage = makeStorage() } = {}) {
  const assigned = []
  const replaced = []
  const urlObj = new URL(href)
  const location = {
    origin: urlObj.origin,
    href: urlObj.href,
    hash: urlObj.hash,
    assign(target) { assigned.push(String(target)); location.href = String(target) },
  }
  const history = {
    state: null,
    replaceState(state, _title, target) {
      this.state = state
      replaced.push(String(target))
      location.href = String(target)
      location.hash = new URL(location.href).hash
    },
    pushState(state, _title, target) {
      this.state = state
      location.href = String(target)
      location.hash = new URL(location.href).hash
    },
  }
  globalThis.location = location
  globalThis.history = history
  globalThis.sessionStorage = storage
  return { storage, assigned, replaced, location, history }
}

registerHooks({
  resolve(spec, ctx, nextResolve) {
    if (spec === '../src/projectPicker.ts' || spec === 'project-picker-under-test') {
      return { url: 'project-picker:module', shortCircuit: true }
    }
    return nextResolve(spec, ctx)
  },
  load(url, ctx, nextLoad) {
    if (url === 'project-picker:module') return { format: 'module', source: pickerSource, shortCircuit: true }
    return nextLoad(url, ctx)
  },
})

const picker = await import('project-picker-under-test')
const STATE_KEY = 'kimicode.project-authorization'
const DRAFT_KEY = 'kimicode.project-path-draft'

function seedPending(overrides = {}) {
  const pending = { state: 'a'.repeat(32), method: 'pickSharedFile', draft: '', time: Date.now(), ...overrides }
  sessionStorage.setItem(STATE_KEY, JSON.stringify(pending))
  return pending
}

function callbackUrl({ method = 'pickSharedFile', state, status = 'success', appName = 'kimicode', path, error, extra = {} } = {}) {
  const url = new URL('http://nas.local/app/kimicode/index.html')
  url.searchParams.set('method', method)
  url.searchParams.set('state', state)
  url.searchParams.set('appName', appName)
  url.searchParams.set('status', status)
  if (path !== undefined) url.searchParams.set('path', path)
  if (error !== undefined) url.searchParams.set('error', error)
  for (const [k, v] of Object.entries(extra)) url.searchParams.set(k, v)
  url.hash = 'authorization'
  return url.href
}

test('发起选择：生成一次性 hex state、保存手输草稿并跳转飞牛共享目录选择路由', () => {
  const env = installBrowser()
  picker.authorizeProject(undefined, '/vol1/1000/my-draft')
  assert.equal(env.assigned.length, 1)
  const url = new URL(env.assigned[0])
  assert.equal(url.origin, 'http://nas.local')
  assert.equal(url.pathname, '/app-auth/pick-shared-file')
  assert.equal(url.searchParams.get('appName'), 'kimicode')
  assert.equal(url.searchParams.get('redirectUri'), 'http://nas.local/app/kimicode/index.html')
  assert.equal(url.searchParams.get('sidebarGroup'), 'myFiles,otherShare,favorites')
  assert.equal(url.searchParams.get('path'), null)
  const state = url.searchParams.get('state')
  assert.match(state, /^[0-9a-f]{32}$/)
  const pending = JSON.parse(env.storage.data.get(STATE_KEY))
  assert.equal(pending.state, state)
  assert.equal(pending.method, 'pickSharedFile')
  assert.equal(pending.draft, '/vol1/1000/my-draft')
  assert.equal(picker.readProjectDraft(), '/vol1/1000/my-draft')
})

test('发起重新授权：带原目录 path 并使用 authorizeSharedFile', () => {
  const env = installBrowser()
  picker.authorizeProject('/vol1/existing', '/vol1/manual')
  const url = new URL(env.assigned[0])
  assert.equal(url.pathname, '/app-auth/authorize-shared-file')
  assert.equal(url.searchParams.get('path'), '/vol1/existing')
  assert.equal(JSON.parse(env.storage.data.get(STATE_KEY)).method, 'authorizeSharedFile')
})

test('sessionStorage 不可写时拒绝跳转（不落盘 state 不出发），跳转抛错时清理 pending', () => {
  const env = installBrowser()
  env.storage.failSet = true
  assert.throws(() => picker.authorizeProject(undefined, '/vol1/draft'))
  assert.equal(env.assigned.length, 0)

  installBrowser()
  globalThis.location.assign = () => { throw new Error('blocked') }
  assert.throws(() => picker.authorizeProject(undefined, '/vol1/draft'))
  assert.equal(globalThis.sessionStorage.getItem(STATE_KEY), null)
})

test('非回调地址不消费 pending state，readProjectDraft 在存储异常时安全回空', () => {
  const env = installBrowser()
  seedPending()
  assert.equal(picker.readProjectAuthorization(), null)
  assert.notEqual(env.storage.data.get(STATE_KEY), undefined)
  env.storage.failGet = true
  assert.equal(picker.readProjectDraft(), '')
  env.storage.failSet = true
  picker.saveProjectDraft('/vol1/x')
  picker.clearProjectDraft()
})

test('取消回调（status=cancel）：返回 cancelled=true、不报错、保留手输草稿、消费 state 并清理 URL', () => {
  const env = installBrowser({
    href: callbackUrl({ state: 'b'.repeat(32), status: 'cancel', extra: { keep: '1' } }),
  })
  seedPending({ state: 'b'.repeat(32), draft: '/vol1/1000/typed' })
  const result = picker.readProjectAuthorization()
  assert.equal(result.cancelled, true)
  assert.equal(result.error, '')
  assert.deepEqual(result.paths, [])
  assert.equal(result.draft, '/vol1/1000/typed')
  assert.equal(env.storage.data.has(STATE_KEY), false, '一次性 state 必须消费')
  const clean = new URL(globalThis.location.href)
  for (const key of ['method', 'state', 'status', 'appName', 'path', 'error']) assert.equal(clean.searchParams.get(key), null)
  assert.equal(clean.searchParams.get('keep'), '1')
  assert.equal(clean.hash, '#authorization')
  // 重放同一回调：state 已消费，拒绝二次使用
  installBrowser({ href: callbackUrl({ state: 'b'.repeat(32), status: 'cancel' }) })
  assert.equal(picker.readProjectAuthorization().error.includes('无法校验'), true)
})

test('取消变体：cancelled/canceled、cancel 附带 access_denied、user_canceled 错误码均按取消处理', () => {
  for (const params of [
    { status: 'cancelled' },
    { status: 'canceled' },
    { status: 'cancel', error: 'access_denied' },
    { status: '', error: 'user_canceled' },
    { status: 'aborted' },
  ]) {
    const env = installBrowser({ href: callbackUrl({ state: 'c'.repeat(32), ...params }) })
    seedPending({ state: 'c'.repeat(32), draft: '/vol1/draft' })
    const result = picker.readProjectAuthorization()
    assert.equal(result.cancelled, true, JSON.stringify(params))
    assert.equal(result.error, '')
    assert.equal(result.draft, '/vol1/draft')
  }
})

test('真实错误不误判为取消：status=error&error=access_denied 保留权限拒绝文案与草稿', () => {
  installBrowser({ href: callbackUrl({ state: 'd'.repeat(32), status: 'error', error: 'access_denied' }) })
  seedPending({ state: 'd'.repeat(32), draft: '/vol1/typed' })
  const result = picker.readProjectAuthorization()
  assert.equal(result.cancelled, undefined)
  assert.match(result.error, /目录授权被拒绝/)
  assert.equal(result.draft, '/vol1/typed')
})

test('state 不符、appName 不符、过期或未来时间的回调一律拒绝（含 status=cancel）', () => {
  const cases = [
    { pending: { state: 'e'.repeat(32) }, query: { state: 'f'.repeat(32) }, expect: '无法校验' },
    { pending: { state: 'e'.repeat(32) }, query: { appName: 'other-app' }, expect: '无法校验' },
    { pending: { state: 'e'.repeat(32), time: Date.now() - 11 * 60_000 }, query: {}, expect: '无法校验' },
    { pending: { state: 'e'.repeat(32), time: Date.now() + 5 * 60_000 }, query: {}, expect: '无法校验' },
    { pending: null, query: {}, expect: '无法校验' },
  ]
  for (const item of cases) {
    const state = item.pending?.state ?? 'e'.repeat(32)
    const env = installBrowser({ href: callbackUrl({ state, status: 'cancel', ...item.query }) })
    if (item.pending) seedPending(item.pending)
    const result = picker.readProjectAuthorization()
    assert.match(result.error, new RegExp(item.expect))
    assert.notEqual(result.cancelled, true)
    assert.equal(env.storage.data.has(STATE_KEY), false, '坏 state 也要消费掉防止重试占用')
  }
})

test('pending JSON 损坏或 sessionStorage 读取抛错时不抛出异常并返回明确错误', () => {
  const env = installBrowser({ href: callbackUrl({ state: '1'.repeat(32), status: 'success' }) })
  env.storage.setItem(STATE_KEY, '{bad-json')
  assert.match(picker.readProjectAuthorization().error, /无法解析|无法校验/)

  const env2 = installBrowser({ href: callbackUrl({ state: '1'.repeat(32), status: 'success' }) })
  seedPending({ state: '1'.repeat(32) })
  env2.storage.failGet = true
  assert.match(picker.readProjectAuthorization().error, /无法/)
  assert.doesNotThrow(() => picker.readProjectDraft())
})

test('选择成功：解析 JSON 数组去重、容忍纯路径字符串、拒绝空数组和越界相对路径', () => {
  const env = installBrowser({ href: callbackUrl({ state: '2'.repeat(32), path: JSON.stringify(['/vol1/a', '/vol1/b', '/vol1/a', 'relative', '/vol2/\u0000bad']) }) })
  seedPending({ state: '2'.repeat(32), draft: '/vol1/old' })
  const result = picker.readProjectAuthorization()
  assert.deepEqual(result.paths, ['/vol1/a', '/vol1/b'])
  assert.equal(result.error, '')

  installBrowser({ href: callbackUrl({ state: '3'.repeat(32), path: '/vol1/plain-path' }) })
  seedPending({ state: '3'.repeat(32) })
  assert.deepEqual(picker.readProjectAuthorization().paths, ['/vol1/plain-path'])

  installBrowser({ href: callbackUrl({ state: '4'.repeat(32), path: '[]' }) })
  seedPending({ state: '4'.repeat(32), draft: '/vol1/draft' })
  const empty = picker.readProjectAuthorization()
  assert.match(empty.error, /未获取到有效目录路径/)
  assert.equal(empty.draft, '/vol1/draft')
})

test('续期授权成功与路径不一致校验保持原契约，replaceState 异常不阻断', () => {
  installBrowser({ href: callbackUrl({ method: 'authorizeSharedFile', state: '5'.repeat(32), path: JSON.stringify(['/vol1/ws']) }) })
  seedPending({ method: 'authorizeSharedFile', path: '/vol1/ws', state: '5'.repeat(32), draft: '/vol1/keep' })
  const ok = picker.readProjectAuthorization()
  assert.equal(ok.renewPath, '/vol1/ws')
  assert.equal(ok.draft, '/vol1/keep')

  const env = installBrowser({ href: callbackUrl({ method: 'authorizeSharedFile', state: '6'.repeat(32), path: JSON.stringify(['/vol1/other']) }) })
  seedPending({ method: 'authorizeSharedFile', path: '/vol1/ws', state: '6'.repeat(32) })
  history.replaceState = () => { throw new Error('denied') }
  const bad = picker.readProjectAuthorization()
  assert.match(bad.error, /与原工作区不一致/)
  assert.equal(bad.renewPath, undefined)
  assert.equal(env.storage.data.has(STATE_KEY), false)
})

// ---------------------------------------------------------------------------
// App.vue 集成测试（SFC 编译 + memory renderer）
// ---------------------------------------------------------------------------

function createMemoryRenderer() {
  function makeEl(tag) {
    const listeners = {}
    return {
      type: 'el', tag, tagName: tag.toUpperCase(), props: {}, children: [], parent: null,
      text: '', selectedIndex: -1, multiple: false, open: false, value: '',
      get options() { return this.children.filter(c => c.tag === 'option') },
      addEventListener(name, fn) { (listeners[name] ||= []).push(fn) },
      removeEventListener(name, fn) { listeners[name] = (listeners[name] || []).filter(f => f !== fn) },
      emitEvent(type, extra = {}) {
        const event = { target: this, preventDefault() {}, stopPropagation() {}, ...extra }
        for (const fn of [...(listeners[type] || [])]) fn(event)
        const prop = this.props['on' + type[0].toUpperCase() + type.slice(1)]
        if (typeof prop === 'function') prop(event)
      },
      showModal() { this.open = true },
      close() { this.open = false },
      focus() {},
      scrollIntoView() {},
    }
  }
  function textOf(node) {
    if (!node || node.type === '#comment') return ''
    if (node.type === '#text') return node.text || ''
    return (node.text || '') + node.children.map(textOf).join('')
  }
  function findAll(root, pred, out = []) {
    if (!root) return out
    if (pred(root)) out.push(root)
    for (const child of root.children || []) findAll(child, pred, out)
    return out
  }
  const nodeOps = {
    createElement: makeEl,
    createText: text => ({ type: '#text', text, children: [] }),
    createComment: () => ({ type: '#comment', children: [] }),
    setText: (node, text) => { node.text = text },
    setElementText: (el, text) => { el.text = text; el.children = [] },
    parentNode: node => node.parent || null,
    nextSibling: node => {
      const kids = node.parent ? node.parent.children : []
      const idx = kids.indexOf(node)
      return idx >= 0 ? kids[idx + 1] || null : null
    },
    insert: (child, parent, anchor = null) => {
      const idx = parent.children.indexOf(child)
      if (idx !== -1) parent.children.splice(idx, 1)
      child.parent = parent
      if (anchor == null) parent.children.push(child)
      else {
        const at = parent.children.indexOf(anchor)
        if (at === -1) parent.children.push(child)
        else parent.children.splice(at, 0, child)
      }
    },
    remove: child => {
      const parent = child.parent
      if (!parent) return
      const idx = parent.children.indexOf(child)
      if (idx !== -1) parent.children.splice(idx, 1)
      child.parent = null
    },
    patchProp: (el, key, prev, next) => {
      el.props[key] = next
      if (key === 'value') { el.value = next ?? ''; el._value = next }
    },
    querySelector: () => null,
    setScopeId: () => {},
    insertStaticContent: () => [null, null],
  }
  return { renderer: createRenderer(nodeOps), makeEl, textOf, findAll }
}

function compileApp() {
  const file = fileURLToPath(new URL('../src/App.vue', import.meta.url))
  const source = readFileSync(file, 'utf8')
  const { descriptor } = parse(source, { filename: file })
  const id = 'appprojectpicker'
  const script = compileScript(descriptor, { id, inlineTemplate: false })
  const tpl = compileTemplate({
    source: descriptor.template.content, filename: file, id, scoped: false,
    compilerOptions: { bindingMetadata: script.bindings },
  })
  let code = script.content.replace('export default', 'const _sfc_main =') + '\n'
    + tpl.code.replace('export function render', 'function render')
    + '\n_sfc_main.render = render\nexport default _sfc_main\n'
  code = code.replaceAll('import.meta.env.BASE_URL', "'/app/kimicode/'")
  code = code.replaceAll('import.meta.env.VITE_APP_VERSION', "''")
  return ts.transpileModule(code, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText
}

function makeStatus(projects = []) {
  return {
    owner: null,
    current_user: { uid: 1000, username: 'admin' },
    authenticated: true,
    service: 'running',
    projects,
    kimi_version: '2.10.1',
    engine_installed: true,
    error: null,
    native_web: true,
    web_source: 'native',
    workspace_available: true,
    workspace_message: '',
    setup_completed: true,
    startup: 'follow',
    health: null,
  }
}

const { renderer, makeEl, textOf, findAll } = createMemoryRenderer()
const appJs = compileApp()
const appModuleUrl = 'app-under-test:App.vue'
const pickerModuleUrl = 'app-under-test:picker'
const stubModuleUrl = 'app-under-test:stub'
const vueUrl = import.meta.resolve('vue')

globalThis.__appHarness = null

registerHooks({
  resolve(spec, ctx, nextResolve) {
    if (spec === appModuleUrl) return { url: appModuleUrl, shortCircuit: true }
    if (ctx.parentURL === appModuleUrl) {
      if (spec === 'vue') return { url: vueUrl, shortCircuit: true }
      if (spec === './projectPicker') return { url: pickerModuleUrl, shortCircuit: true }
      if (spec === './api') return { url: appModuleUrl + ':api', shortCircuit: true }
      if (spec === './i18n') return { url: appModuleUrl + ':i18n', shortCircuit: true }
      if (spec === './setup') return { url: new URL('../src/setup.ts', import.meta.url).href, shortCircuit: true }
      if (spec === './viewRouting') return { url: new URL('../src/viewRouting.ts', import.meta.url).href, shortCircuit: true }
      if (spec === './health') return { url: new URL('../src/health.ts', import.meta.url).href, shortCircuit: true }
      if (spec === './metrics') return { url: new URL('../src/metrics.ts', import.meta.url).href, shortCircuit: true }
      if (spec.endsWith('.vue')) return { url: stubModuleUrl, shortCircuit: true }
      if (spec === 'fnos-console-ui/clipboard') return { url: appModuleUrl + ':clipboard', shortCircuit: true }
    }
    return nextResolve(spec, ctx)
  },
  load(url, ctx, nextLoad) {
    if (url === appModuleUrl) return { format: 'module', source: appJs, shortCircuit: true }
    if (url === pickerModuleUrl) return { format: 'module', source: pickerSource, shortCircuit: true }
    if (url === stubModuleUrl) return { format: 'module', source: 'export default { render: () => null }', shortCircuit: true }
    if (url === appModuleUrl + ':clipboard') return { format: 'module', source: 'export const copyText = async () => ({ status: "unsupported" })', shortCircuit: true }
    if (url === appModuleUrl + ':i18n') {
      return {
        format: 'module',
        source: `export function t(key, params) {
          const dict = globalThis.__appHarness?.dict || globalThis.__zhCN
          let s = dict[key] || globalThis.__zhCN[key] || key
          for (const [k, v] of Object.entries(params || {})) s = s.replaceAll('{' + k + '}', String(v))
          return s
        }`,
        shortCircuit: true,
      }
    }
    if (url === appModuleUrl + ':api') {
      return {
        format: 'module',
        source: `
          export class ApiError extends Error { constructor(status, message) { super(message); this.status = status } }
          export const WORKSPACE_URL = '/app/kimicode/web/'
          export const errorMessage = e => e?.message || String(e)
          const h = () => globalThis.__appHarness
          export const getStatus = () => h().getStatus()
          export const getDevice = () => Promise.resolve({ state: 'none', code: null })
          export const getLogs = () => Promise.resolve('')
          export const removeProject = () => Promise.resolve()
          export const renewProject = (path) => h().renewProject(path)
          export const setProject = (path) => h().setProject(path)
          export const setService = () => Promise.resolve()
          export const setStartup = () => Promise.resolve()
          export const startDevice = () => Promise.resolve({ state: 'none' })
        `,
        shortCircuit: true,
      }
    }
    return nextLoad(url, ctx)
  },
})
globalThis.__zhCN = zhCN

const appModule = await import(appModuleUrl)

function setupAppEnv({ href = 'http://nas.local/app/kimicode/index.html#authorization', projects, dict = zhCN, renewImpl, storage } = {}) {
  const env = installBrowser({ href, storage })
  const listeners = new Map()
  const windowObj = {
    location: env.location,
    setTimeout: (fn, ms) => { const t = setTimeout(fn, ms); t.unref?.(); return t },
    clearTimeout: t => clearTimeout(t),
    setInterval: () => 1,
    clearInterval: () => {},
    addEventListener: (name, fn) => { (listeners.get(name) || (listeners.set(name, []), listeners.get(name))).push(fn) },
    removeEventListener: (name, fn) => listeners.set(name, (listeners.get(name) || []).filter(f => f !== fn)),
    dispatch(name, event = {}) { for (const fn of [...(listeners.get(name) || [])]) fn(event) },
  }
  globalThis.window = windowObj
  globalThis.document = {
    title: '',
    hidden: false,
    titleEl: null,
    addEventListener() {},
    removeEventListener() {},
    querySelector: () => null,
    createElement: () => makeEl('div'),
    body: makeEl('body'),
  }
  globalThis.EventSource = class { close() {} }
  globalThis.history = {
    ...env.history,
    pushState(state, _t, target) {
      if (String(target).startsWith('#')) env.location.href = 'http://nas.local/app/kimicode/' + target
      else env.location.href = String(target)
      env.location.hash = new URL(env.location.href).hash
      globalThis.history.state = state
    },
    replaceState(state, _t, target) {
      if (String(target).startsWith('#')) env.location.href = 'http://nas.local/app/kimicode/' + target
      else env.location.href = String(target)
      env.location.hash = new URL(env.location.href).hash
      globalThis.history.state = state
    },
  }
  const renewCalls = []
  globalThis.__appHarness = {
    dict,
    renewProject: renewImpl || (async path => { renewCalls.push(path) }),
    getStatus: async () => makeStatus(projects ?? []),
    setProject: async () => {},
  }
  return { ...env, listeners, renewCalls, windowObj }
}

async function mountApp(env) {
  const root = makeEl('root')
  const app = appModule.default
  const instance = renderer.createApp(app)
  instance.mount(root)
  const flush = async () => {
    for (let i = 0; i < 5; i++) {
      await nextTick()
      await new Promise(resolve => setTimeout(resolve, 0))
    }
  }
  await flush()
  const input = () => findAll(root, n => n.props?.id === 'project-path')[0]
  const pathError = () => findAll(root, n => n.props?.id === 'path-error')[0]
  const projectCard = () => findAll(root, n => n.tag === 'section' && n.props?.['aria-labelledby'] === 'project-title')[0]
  const pickButton = () => findAll(projectCard(), n => n.tag === 'button' && 'aria-busy' in (n.props || {}))[0]
  const infoNotices = () => findAll(projectCard(), n => (n.props?.class || '').includes('notice-info'))
  return {
    root, instance, flush, renewCalls: env.renewCalls,
    text: () => textOf(root),
    input, pathError, pickButton, infoNotices,
    async type(value) { const el = input(); el.value = value; el.emitEvent('input'); await flush() },
    unmount() { instance.unmount() },
  }
}

test('App 集成：手输草稿随输入写入 sessionStorage，刷新后回填且跨分区切换不丢', async () => {
  const env = setupAppEnv()
  const m = await mountApp(env)
  await m.type('/vol1/1000/unsaved-draft')
  assert.equal(env.storage.data.get(DRAFT_KEY), '/vol1/1000/unsaved-draft')
  m.unmount()

  // 模拟整页刷新（内存 ref 清空，只剩 sessionStorage）
  globalThis.location.href = 'http://nas.local/app/kimicode/index.html#authorization'
  globalThis.location.hash = '#authorization'
  const m2 = await mountApp(env)
  assert.equal(m2.input().value, '/vol1/1000/unsaved-draft')
  m2.unmount()
})

test('App 集成：点击选择后进入加载态防重复点击，bfcache pageshow 返回恢复可点', async () => {
  const env = setupAppEnv()
  const m = await mountApp(env)
  const btn = m.pickButton()
  assert.equal(btn.props.disabled, false)
  btn.emitEvent('click')
  await m.flush()
  assert.equal(env.assigned.length, 1)
  assert.match(env.assigned[0], /\/app-auth\/pick-shared-file\?/)
  assert.equal(m.pickButton().props.disabled, true)
  assert.ok(m.text().includes(zhCN['project.picking']))
  assert.ok(m.text().includes(zhCN['project.pickingHint']))
  // 即使程序化重复触发 click，守卫仍拒绝二次跳转
  for (const fn of [m.pickButton().props.onClick].flat()) if (fn) fn({ preventDefault() {} })
  assert.equal(env.assigned.length, 1)

  globalThis.window.dispatch('pageshow', { persisted: true })
  await m.flush()
  assert.equal(m.pickButton().props.disabled, false)
  m.unmount()
})

test('App 集成：飞牛取消返回显示中性提示而非红色错误，手输草稿恢复且 state 一次性消费', async () => {
  const env = setupAppEnv()
  const first = await mountApp(env)
  await first.type('/vol1/1000/manual-draft')
  first.pickButton().emitEvent('click')
  await first.flush()
  const state = new URL(env.assigned[0]).searchParams.get('state')
  first.unmount()

  const cbEnv = setupAppEnv({ href: callbackUrl({ state, status: 'cancel' }), storage: env.storage })
  const m = await mountApp(cbEnv)
  assert.equal(m.input().value, '/vol1/1000/manual-draft')
  assert.equal(m.pathError(), undefined, '取消不应出现 #path-error 红错')
  assert.equal(m.infoNotices().length, 1)
  assert.ok(m.text().includes(zhCN['project.pickCancelled']))
  assert.doesNotMatch(m.text(), /project\.pickCancelled/)
  assert.equal(m.pickButton().props.disabled, false)
  assert.equal(cbEnv.storage.data.has(STATE_KEY), false)
  m.unmount()
})

test('App 集成：选择成功回填首个目录并保留多选下拉、提示核对后新增', async () => {
  const cbEnv = setupAppEnv({ href: callbackUrl({ state: '7'.repeat(32), status: 'success', path: JSON.stringify(['/vol1/picked-a', '/vol1/picked-b']) }) })
  seedPending({ state: '7'.repeat(32), draft: '/vol1/manual-before' })
  const m = await mountApp(cbEnv)
  assert.equal(m.input().value, '/vol1/picked-a')
  assert.equal(m.pathError(), undefined)
  assert.ok(m.text().includes(zhCN['project.pickSelected']))
  const select = findAll(m.root, n => n.tag === 'select' && n.props?.id === 'authorized-path')[0]
  assert.ok(select)
  assert.equal(select.options.length, 2)
  m.unmount()
})

test('App 集成：重新授权被拒绝仍按原契约显示 #path-error，取消续期不触发 renew 请求', async () => {
  const ws = { path: '/vol1/ws', authorized: false, writable: false }
  const env1 = setupAppEnv({ projects: [ws] })
  const m1 = await mountApp(env1)
  const renewBtn = findAll(m1.root, n => n.tag === 'button' && (n.props?.class || '').includes('renew'))[0]
  renewBtn.emitEvent('click')
  await m1.flush()
  const state1 = new URL(env1.assigned[0]).searchParams.get('state')
  m1.unmount()

  const deniedEnv = setupAppEnv({ href: callbackUrl({ method: 'authorizeSharedFile', state: state1, status: 'error', error: 'access_denied' }), projects: [ws] })
  deniedEnv.storage.data.set(STATE_KEY, JSON.stringify({ state: state1, method: 'authorizeSharedFile', path: '/vol1/ws', draft: '/vol1/manual-x', time: Date.now() }))
  const m2 = await mountApp(deniedEnv)
  assert.ok(m2.pathError(), 'access_denied 必须有 #path-error')
  assert.match(textOf(m2.pathError()), /目录授权被拒绝/)
  assert.equal(m2.renewCalls.length, 0)
  m2.unmount()

  const cancelEnv = setupAppEnv({ href: callbackUrl({ method: 'authorizeSharedFile', state: '8'.repeat(32), status: 'cancel' }), projects: [ws] })
  seedPending({ method: 'authorizeSharedFile', path: '/vol1/ws', state: '8'.repeat(32), draft: '/vol1/manual-y' })
  const m3 = await mountApp(cancelEnv)
  assert.equal(m3.pathError(), undefined)
  assert.equal(m3.renewCalls.length, 0)
  assert.equal(m3.input().value, '/vol1/manual-y')
  assert.match(m3.text(), /已取消目录选择/)
  m3.unmount()
})

test('四个 picker 文案在 App.vue 中直接通过 t 渲染中英文真实词典值', async () => {
  const keys = ['project.picking', 'project.pickingHint', 'project.pickCancelled', 'project.pickSelected']
  for (const key of keys) {
    assert.equal(typeof zhCN[key], 'string')
    assert.equal(typeof en[key], 'string')
    assert.notEqual(en[key], zhCN[key])
  }

  const appSource = readFileSync(fileURLToPath(new URL('../src/App.vue', import.meta.url)), 'utf8')
  assert.equal(appSource.includes('pickerText'), false)
  for (const key of keys) assert.ok(appSource.includes(`t('${key}')`))

  const zhEnv = setupAppEnv({ dict: zhCN })
  const zm = await mountApp(zhEnv)
  zm.pickButton().emitEvent('click')
  await zm.flush()
  assert.ok(zm.text().includes(zhCN['project.picking']))
  assert.ok(zm.text().includes(zhCN['project.pickingHint']))
  zm.unmount()

  const enEnv = setupAppEnv({ dict: en })
  const em = await mountApp(enEnv)
  assert.ok(em.text().includes(en['project.pickDir']))
  em.pickButton().emitEvent('click')
  await em.flush()
  assert.ok(em.text().includes(en['project.picking']))
  assert.ok(em.text().includes(en['project.pickingHint']))
  em.unmount()

  const enCancel = setupAppEnv({
    href: callbackUrl({ state: '9'.repeat(32), status: 'cancel' }),
    dict: en,
  })
  seedPending({ state: '9'.repeat(32), draft: '/vol1/en-draft' })
  const cm = await mountApp(enCancel)
  assert.ok(cm.text().includes(en['project.pickCancelled']))
  assert.ok(!cm.text().includes('project.pickCancelled'))
  cm.unmount()

  const enSelect = setupAppEnv({
    href: callbackUrl({ state: 'a1'.repeat(16), status: 'success', path: JSON.stringify(['/vol1/picked-en']) }),
    dict: en,
  })
  seedPending({ state: 'a1'.repeat(16) })
  const sm = await mountApp(enSelect)
  assert.ok(sm.text().includes(en['project.pickSelected']))
  assert.ok(!sm.text().includes('project.pickSelected'))
  sm.unmount()
})
