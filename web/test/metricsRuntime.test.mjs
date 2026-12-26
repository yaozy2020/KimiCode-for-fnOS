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

const srcUrl = name => new URL(`../src/${name}.ts`, import.meta.url).href
const metricsModuleUrl = srcUrl('metrics')
const apiModuleUrl = srcUrl('api')
const tsModuleUrls = new Set([
  metricsModuleUrl,
  apiModuleUrl,
  srcUrl('health'),
  srcUrl('projectPicker'),
  srcUrl('setup'),
  srcUrl('viewRouting'),
])

function compileApp() {
  const file = fileURLToPath(new URL('../src/App.vue', import.meta.url))
  const source = readFileSync(file, 'utf8')
  const { descriptor } = parse(source, { filename: file })
  const id = 'appmetricsruntime'
  const script = compileScript(descriptor, { id, inlineTemplate: false })
  const tpl = compileTemplate({
    source: descriptor.template.content, filename: file, id, scoped: false,
    compilerOptions: { bindingMetadata: script.bindings },
  })
  let code = script.content.replace('export default', 'const _sfc_main =') + '\n'
    + tpl.code.replace('export function render', 'function render')
    + '\n_sfc_main.render = render\nexport default _sfc_main\n'
  code = code.replaceAll('import.meta.env.BASE_URL', "'/app/kimicode/'")
  code = code.replaceAll('import.meta.env.VITE_APP_VERSION', "'1.0.0-test'")
  return ts.transpileModule(code, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText
}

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
        const event = { target: this, currentTarget: this, preventDefault() {}, stopPropagation() {}, ...extra }
        for (const fn of [...(listeners[type] || [])]) fn(event)
        const prop = this.props['on' + type[0].toUpperCase() + type.slice(1)]
        if (typeof prop === 'function') return prop(event)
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

const { renderer, makeEl, textOf, findAll } = createMemoryRenderer()
const appModuleUrl = 'app-metrics-test:App.vue'
const i18nModuleUrl = 'app-metrics-test:i18n'
const stubModuleUrl = 'app-metrics-test:stub'
const clipboardModuleUrl = 'app-metrics-test:clipboard'
const vueUrl = import.meta.resolve('vue')
const tsRelativeModules = Object.fromEntries(
  [...tsModuleUrls].flatMap(url => {
    const name = `./${fileURLToPath(url).split('/').pop()}`
    return [[name, url], [name.slice(0, -3), url]]
  }),
)

registerHooks({
  resolve(spec, ctx, nextResolve) {
    if (spec === appModuleUrl) return { url: appModuleUrl, shortCircuit: true }
    if (ctx.parentURL === appModuleUrl || (ctx.parentURL && tsModuleUrls.has(ctx.parentURL))) {
      if (spec === 'vue') return { url: vueUrl, shortCircuit: true }
      if (spec === './i18n') return { url: i18nModuleUrl, shortCircuit: true }
      if (spec.endsWith('.vue')) return { url: stubModuleUrl, shortCircuit: true }
      if (spec === 'fnos-console-ui/clipboard') return { url: clipboardModuleUrl, shortCircuit: true }
      if (tsRelativeModules[spec]) return { url: tsRelativeModules[spec], shortCircuit: true }
    }
    return nextResolve(spec, ctx)
  },
  load(url, ctx, nextLoad) {
    if (url === appModuleUrl) return { format: 'module', source: appJs, shortCircuit: true }
    if (url === stubModuleUrl) return { format: 'module', source: 'export default { render: () => null }', shortCircuit: true }
    if (url === clipboardModuleUrl) return { format: 'module', source: 'export const copyText = async () => ({ status: "unsupported" })', shortCircuit: true }
    if (url === i18nModuleUrl) {
      return {
        format: 'module',
        source: `export function t(key, params) {
          const dict = globalThis.__metricsAppEnv?.dict || globalThis.__zhCN
          let s = dict[key] || globalThis.__zhCN[key] || key
          for (const [k, v] of Object.entries(params || {})) s = s.replaceAll('{' + k + '}', String(v))
          return s
        }`,
        shortCircuit: true,
      }
    }
    if (tsModuleUrls.has(url)) {
      const source = readFileSync(fileURLToPath(url), 'utf8').replaceAll('import.meta.env.BASE_URL', "'/app/kimicode/'")
      return {
        format: 'module',
        source: ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText,
        shortCircuit: true,
      }
    }
    return nextLoad(url, ctx)
  },
})

const appJs = compileApp()
globalThis.__zhCN = zhCN
const appModule = await import(appModuleUrl)

function rawMetrics(overrides = {}) {
  return { pid: 4242, uptime_s: 3661, cpu_ticks: 1000, mem_kb: 102400, clk_tck: 100, ...overrides }
}

function statusPayload(overrides = {}) {
  const projects = [{ path: '/vol1/ws', authorized: true, writable: true }]
  return {
    owner: null,
    current_user: { uid: 1000, username: 'admin' },
    authenticated: true,
    service: 'running',
    project: projects[0],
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
    metrics: rawMetrics(),
    ...overrides,
  }
}

function setupBackendEnv(t, initialStatus, { dict = zhCN } = {}) {
  const backend = { status: initialStatus, serviceCalls: [], statusRequests: 0 }
  const saved = new Map()
  const replaceGlobal = (key, value) => {
    saved.set(key, Object.getOwnPropertyDescriptor(globalThis, key))
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true })
  }
  const cleanups = []
  t.after(() => {
    for (const fn of cleanups.splice(0).reverse()) fn()
    for (const [key, desc] of saved) {
      if (desc) Object.defineProperty(globalThis, key, desc)
      else delete globalThis[key]
    }
    delete globalThis.__metricsAppEnv
  })

  let fakeNow = 1_700_000_000_000
  const RealDate = globalThis.Date
  class FakeDate extends RealDate {}
  FakeDate.now = () => fakeNow
  replaceGlobal('Date', FakeDate)

  const jsonResponse = body => new Response(JSON.stringify(body), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  })

  replaceGlobal('fetch', async (input, init = {}) => {
    const url = new URL(typeof input === 'string' ? input : input.url, 'http://nas.local')
    const path = url.pathname.replace('/app/kimicode/api', '')
    const method = (init.method || 'GET').toUpperCase()
    if (path === '/csrf') return jsonResponse({ token: 'csrf-token-for-metrics', expires_in: 600 })
    if (path === '/status' && method === 'GET') {
      backend.statusRequests += 1
      return jsonResponse(backend.status)
    }
    if ((path === '/service/start' || path === '/service/stop') && method === 'POST') {
      assert.equal(init.headers.get('X-Kimicode-CSRF'), 'csrf-token-for-metrics')
      const action = path.endsWith('start') ? 'start' : 'stop'
      backend.serviceCalls.push(action)
      if (typeof backend.onServiceCall === 'function') backend.onServiceCall(action, backend)
      return jsonResponse({ ok: true })
    }
    throw new Error(`unexpected fetch: ${method} ${url.href}`)
  })

  const locationUrl = new URL('http://nas.local/app/kimicode/index.html#overview')
  const location = {
    origin: locationUrl.origin,
    href: locationUrl.href,
    hash: locationUrl.hash,
    pathname: locationUrl.pathname,
    search: locationUrl.search,
    assign(target) { location.href = String(target); location.hash = new URL(location.href).hash },
  }
  replaceGlobal('location', location)
  replaceGlobal('sessionStorage', {
    data: new Map(),
    getItem(k) { return this.data.has(k) ? this.data.get(k) : null },
    setItem(k, v) { this.data.set(k, String(v)) },
    removeItem(k) { this.data.delete(k) },
  })
  replaceGlobal('history', {
    state: null,
    pushState(state, _t, target) { this.state = state; location.href = String(target); location.hash = new URL(location.href).hash },
    replaceState(state, _t, target) { this.state = state; location.href = String(target); location.hash = new URL(location.href).hash },
  })
  replaceGlobal('EventSource', class { close() {} })

  const windowObj = {
    location,
    setTimeout: (fn, ms) => { const timer = setTimeout(fn, ms); timer.unref?.(); return timer },
    clearTimeout: id => clearTimeout(id),
    setInterval: () => 1,
    clearInterval: () => {},
    addEventListener() {},
    removeEventListener() {},
  }
  replaceGlobal('window', windowObj)
  replaceGlobal('document', {
    title: '',
    hidden: false,
    activeElement: null,
    body: makeEl('body'),
    titleEl: null,
    addEventListener() {},
    removeEventListener() {},
    querySelector: () => null,
    createElement: () => makeEl('div'),
  })
  globalThis.__metricsAppEnv = { dict }

  return {
    backend,
    advance(ms) { fakeNow += ms },
    onCleanup(fn) { cleanups.push(fn) },
  }
}

async function mountOverview(t, initialStatus, options) {
  const env = setupBackendEnv(t, initialStatus, options)
  const root = makeEl('root')
  const instance = renderer.createApp(appModule.default)
  instance.mount(root)
  const flush = async () => {
    for (let i = 0; i < 6; i++) {
      await nextTick()
      await new Promise(resolve => setTimeout(resolve, 0))
    }
  }
  await flush()
  env.onCleanup(() => instance.unmount())

  const metricGrid = () => findAll(root, n => n.tag === 'dl' && (n.props?.class || '').includes('stat-grid'))[0]
  const tiles = () => {
    const grid = metricGrid()
    if (!grid) return null
    return findAll(grid, n => n.tag === 'div' && (n.props?.class || '').split(/\s+/).includes('stat')).map(stat => ({
      label: textOf(findAll(stat, n => n.tag === 'dt')[0]).trim(),
      value: textOf(findAll(stat, n => n.tag === 'dd')[0]).trim(),
    }))
  }
  const buttonByText = text => findAll(root, n => n.tag === 'button' && textOf(n).trim() === text)[0]
  const refresh = async () => {
    const btn = findAll(root, n => n.tag === 'button' && n.props?.['aria-label'] === zhCN['app.refreshStatus'])[0]
    assert.ok(btn, '刷新状态按钮应存在')
    btn.emitEvent('click')
    await flush()
  }

  return {
    env, root, flush, refresh, metricGrid, tiles, buttonByText, text: () => textOf(root),
  }
}

test('运行监控挂载：加载真实 metrics/api，首帧与二次采样按数值渲染 CPU、内存、PID 和时长', async t => {
  const m = await mountOverview(t, statusPayload(), { dict: zhCN })
  const first = m.tiles()
  assert.ok(first, 'running 且有合法 metrics 时必须渲染指标网格')
  assert.equal(m.metricGrid().props['aria-label'], zhCN['overview.metrics.label'])
  assert.deepEqual(first, [
    { label: zhCN['overview.metrics.cpu'], value: '—' },
    { label: zhCN['overview.metrics.memory'], value: '100.0 MB' },
    { label: zhCN['overview.metrics.pid'], value: '4242' },
    { label: zhCN['overview.metrics.uptime'], value: '01:01:01' },
  ])

  // 4 秒内增加 100 个滴答（clk_tck=100）→ 1 秒 CPU / 4 秒墙钟 = 25.0%
  m.env.backend.status = statusPayload({ metrics: rawMetrics({ cpu_ticks: 1100, uptime_s: 3665, mem_kb: 153600 }) })
  m.env.advance(4000)
  await m.refresh()
  assert.deepEqual(m.tiles(), [
    { label: zhCN['overview.metrics.cpu'], value: '25.0%' },
    { label: zhCN['overview.metrics.memory'], value: '150.0 MB' },
    { label: zhCN['overview.metrics.pid'], value: '4242' },
    { label: zhCN['overview.metrics.uptime'], value: '01:01:05' },
  ])
  assert.ok(!m.text().includes('overview.metrics.'), '标签必须经词典翻译而非原样输出 key')
})

test('运行监控挂载：英文词典渲染指标标签，停止后即使残留 metrics 也隐藏，重新启动按新 PID 重置 CPU', async t => {
  const m = await mountOverview(t, statusPayload(), { dict: en })
  assert.deepEqual(m.tiles(), [
    { label: en['overview.metrics.cpu'], value: '—' },
    { label: en['overview.metrics.memory'], value: '100.0 MB' },
    { label: en['overview.metrics.pid'], value: '4242' },
    { label: en['overview.metrics.uptime'], value: '01:01:01' },
  ])

  // 停止接口模拟真实后端：service 已变 stopped，但进程退出前最后一次采样 metrics 仍随 status 返回
  m.env.backend.onServiceCall = (action, backend) => {
    if (action === 'stop') {
      backend.status = statusPayload({ service: 'stopped' })
    } else {
      backend.status = statusPayload({
        service: 'running',
        metrics: rawMetrics({ pid: 5151, uptime_s: 5, cpu_ticks: 10, mem_kb: 51200 }),
      })
    }
  }

  const stopBtn = m.buttonByText(en['service.stop'])
  assert.ok(stopBtn, '运行中必须显示停止按钮')
  stopBtn.emitEvent('click')
  await m.flush()

  assert.deepEqual(m.env.backend.serviceCalls, ['stop'])
  assert.equal(m.metricGrid(), undefined, 'service 非 running 时即使响应带 metrics 也不显示指标网格')
  assert.ok(m.text().includes(en['service.stopped']))
  assert.ok(!m.text().includes('4242'), '停止后不得残留旧进程 PID 文本')

  m.env.advance(10_000)
  const startBtn = m.buttonByText(en['service.start'])
  assert.ok(startBtn, '停止后必须显示启动按钮')
  startBtn.emitEvent('click')
  await m.flush()

  assert.deepEqual(m.env.backend.serviceCalls, ['stop', 'start'])
  assert.deepEqual(m.tiles(), [
    { label: en['overview.metrics.cpu'], value: '—' },
    { label: en['overview.metrics.memory'], value: '50.0 MB' },
    { label: en['overview.metrics.pid'], value: '5151' },
    { label: en['overview.metrics.uptime'], value: '00:00:05' },
  ])
})

test('运行监控挂载：运行中缺失或非法 metrics 被真实 api 清洗为 null 且不渲染网格，恢复后可再显示', async t => {
  const m = await mountOverview(t, statusPayload({ metrics: null }))
  assert.equal(m.metricGrid(), undefined, '后端未提供 metrics 时不显示监控网格')

  m.env.backend.status = statusPayload({ metrics: rawMetrics({ pid: 0, cpu_ticks: -5 }) })
  await m.refresh()
  assert.equal(m.metricGrid(), undefined, 'pid=0 / 负滴答等非法 metrics 经 parseRuntimeMetrics 清洗后不渲染网格')

  m.env.backend.status = statusPayload({ metrics: rawMetrics({ pid: 77, mem_kb: 2048, uptime_s: 59 }) })
  await m.refresh()
  assert.deepEqual(m.tiles(), [
    { label: zhCN['overview.metrics.cpu'], value: '—' },
    { label: zhCN['overview.metrics.memory'], value: '2.0 MB' },
    { label: zhCN['overview.metrics.pid'], value: '77' },
    { label: zhCN['overview.metrics.uptime'], value: '00:00:59' },
  ])
  assert.equal(findAll(m.root, n => (n.props?.class || '').includes('notice-danger')).length, 0, '指标缺失/非法不应触发状态错误提示')
})
