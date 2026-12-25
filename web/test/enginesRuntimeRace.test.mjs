
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { registerHooks } from 'node:module'
import { compileScript, compileTemplate, parse } from '@vue/compiler-sfc'
import ts from 'typescript'
import { createRenderer, nextTick } from 'vue'
import { zhCN } from '../src/locales/zh-CN.ts'
import { en } from '../src/locales/en.ts'

function createMemoryRenderer() {
  function makeEl(tag) {
    const listeners = {}
    return {
      type: 'el', tag, tagName: tag.toUpperCase(), props: {}, children: [], parent: null,
      text: '', selectedIndex: -1, multiple: false, open: false,
      get options() { return this.children.filter(c => c.tag === 'option') },
      addEventListener(name, fn) { (listeners[name] ||= []).push(fn) },
      removeEventListener(name, fn) { listeners[name] = (listeners[name] || []).filter(f => f !== fn) },
      emitEvent(type) {
        const event = { target: this, preventDefault() {}, stopPropagation() {} }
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
    for (const child of root.children || []) {
      if (pred(child)) out.push(child)
      findAll(child, pred, out)
    }
    return out
  }
  const nodeOps = {
    createElement: makeEl,
    createText: (text) => ({ type: '#text', text, children: [] }),
    createComment: (text) => ({ type: '#comment', text, children: [] }),
    setText: (node, text) => { node.text = text },
    setElementText: (el, text) => { el.text = text; el.children = [] },
    parentNode: (node) => node.parent || null,
    nextSibling: (node) => {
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
    remove: (child) => {
      const parent = child.parent
      if (!parent) return
      const idx = parent.children.indexOf(child)
      if (idx !== -1) parent.children.splice(idx, 1)
      child.parent = null
    },
    patchProp: (el, key, prev, next) => {
      el.props[key] = next
      if (key === 'value') { el.value = next; el._value = next }
    },
    querySelector: () => bodyNode,
    setScopeId: () => {},
  }
  return { renderer: createRenderer(nodeOps), makeEl, textOf, findAll }
}

const { renderer, makeEl, textOf, findAll } = createMemoryRenderer()
const bodyNode = makeEl('body')

function compilePanel(file) {
  const source = readFileSync(file, 'utf8')
  const { descriptor } = parse(source, { filename: file })
  const id = 'panel' + Math.random().toString(36).slice(2, 10)
  const script = compileScript(descriptor, { id, inlineTemplate: false })
  const tpl = compileTemplate({
    source: descriptor.template.content, filename: file, id, scoped: false,
    compilerOptions: { bindingMetadata: script.bindings },
  })
  let code = script.content.replace('export default', 'const _sfc_main =') + '\n'
    + tpl.code.replace('export function render', 'function render')
    + '\n_sfc_main.render = render\nexport default _sfc_main\n'
  code = code.replaceAll('import.meta.env.BASE_URL', "'/app/kimicode/'")
  return {
    moduleUrl: 'app-panel:' + id,
    js: ts.transpileModule(code, { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText,
  }
}

async function mountPanel({ fetchImpl, locale = 'zh-CN', props = { service: 'stopped', hasProjects: true, autostart: false }, settle = true }) {
  const file = fileURLToPath(new URL('../src/views/EnginesPanel.vue', import.meta.url))
  const { moduleUrl, js } = compilePanel(file)
  const dict = locale === 'en' ? en : zhCN
  const t = (key, params) => {
    let s = dict[key] || zhCN[key] || key
    for (const [k, v] of Object.entries(params || {})) s = s.replaceAll('{' + k + '}', String(v))
    return s
  }
  globalThis.window = {
    setTimeout: (fn, ms) => { const timer = setTimeout(fn, ms); timer.unref?.(); return timer },
    clearTimeout: (timer) => clearTimeout(timer),
  }
  globalThis.__panelFetch = fetchImpl
  globalThis.__panelT = t
  const vueUrl = import.meta.resolve('vue')
  registerHooks({
    resolve(spec, ctx, nextResolve) {
      if (spec === moduleUrl) return { url: moduleUrl, shortCircuit: true }
      if (ctx.parentURL === moduleUrl) {
        if (spec === 'vue') return { url: vueUrl, shortCircuit: true }
        if (spec === './KimiIcon.vue') return { url: moduleUrl + ':icon', shortCircuit: true }
        if (spec === '../api') return { url: moduleUrl + ':api', shortCircuit: true }
        if (spec === '../i18n') return { url: moduleUrl + ':i18n', shortCircuit: true }
      }
      return nextResolve(spec, ctx)
    },
    load(url, ctx, nextLoad) {
      if (url === moduleUrl) return { format: 'module', source: js, shortCircuit: true }
      if (url === moduleUrl + ':icon') return { format: 'module', source: 'export default { render: () => null }', shortCircuit: true }
      if (url === moduleUrl + ':api') return { format: 'module', source: 'export const authorizedFetch = (...args) => globalThis.__panelFetch(...args)', shortCircuit: true }
      if (url === moduleUrl + ':i18n') return { format: 'module', source: 'export const t = (key, params) => globalThis.__panelT(key, params)', shortCircuit: true }
      return nextLoad(url, ctx)
    },
  })
  const mod = await import(moduleUrl)
  const root = makeEl('root')
  bodyNode.children = []
  const app = renderer.createApp(mod.default, props)
  app.mount(root)
  const panel = {
    app, root,
    rows() { return findAll(root, n => n.tag === 'li' && (n.props?.class || '').includes('engine-row')) },
    row(id) { return this.rows().find(li => findAll(li, n => n.props?.class === 'engine-version').some(el => textOf(el) === id)) },
    selectEl() { return findAll(root, n => n.tag === 'select' && n.props?.name === 'runtime')[0] },
    selectRuntime(value) {
      const select = this.selectEl()
      select.value = value
      for (const opt of select.options) opt.selected = (opt._value ?? opt.value) === value
      select.selectedIndex = select.options.findIndex(o => o.selected)
      select.emitEvent('change')
    },
    submitForm() {
      const form = findAll(root, n => n.tag === 'form' && (n.props?.class || '').includes('engine-install-options'))[0]
      form.props.onSubmit({ preventDefault() {} })
    },
    clickRowButton(id, label) {
      const li = this.row(id)
      assert.ok(li, 'row exists: ' + id)
      const btn = findAll(li, n => n.tag === 'button' && (textOf(n) === label || n.props?.['aria-label'] === label))[0]
      assert.ok(btn, 'button exists: ' + label)
      assert.notEqual(btn.props.disabled, true, 'button enabled: ' + label)
      for (const fn of [btn.props.onClick].flat()) if (fn) fn({ preventDefault() {}, stopPropagation() {} })
    },
    helpText() { return textOf(findAll(root, n => n.props?.id === 'engine-install-help')[0]) },
    text() { return textOf(root) + textOf(bodyNode) },
    async flush(ms = 0) {
      await nextTick()
      if (ms) await new Promise(r => setTimeout(r, ms))
      await nextTick()
      await new Promise(r => setTimeout(r, 0))
      await nextTick()
    },
    unmount() { app.unmount() },
  }
  if (settle) await panel.flush()
  return panel
}

function jsonResponse(data, status = 200) {
  return new Response(JSON.stringify(data), { status, headers: { 'content-type': 'application/json' } })
}
const envPayload = { host: [], sandbox: [], sandbox_status: 'verified', node_installer: { available: true, version: '24.24.0', path: '/node', reason: null } }
const deferred = () => { let resolve, reject; const promise = new Promise((r, j) => { resolve = r; reject = j }); return { promise, resolve, reject } }

const sleep = (ms) => new Promise(r => setTimeout(r, ms))

test('忙时 changeRuntime 立即清理旧目录，旧 catalog 晚到响应不覆盖新 runtime 列表', async () => {
  const nodeCatalogGate = deferred()
  const catalogRequests = []
  let nodeCatalogCount = 0
  const fetchImpl = async (url, init = {}) => {
    const u = new URL(url, 'http://local')
    if (u.pathname.endsWith('/environment')) return jsonResponse(envPayload)
    if (u.pathname.endsWith('/catalog')) {
      const rt = u.searchParams.get('runtime')
      catalogRequests.push(rt)
      if (rt === 'node') {
        nodeCatalogCount += 1
        if (nodeCatalogCount === 1) {
          return jsonResponse({ items: [{ id: '2.10.1-o1-node', version: '2.10.1', runtime: 'node', source: 'official' }], total: 1 })
        }
        await nodeCatalogGate.promise
        return jsonResponse({ items: [{ id: '2.11.0-o2-node', version: '2.11.0', runtime: 'node', source: 'official' }], total: 1 })
      }
      return jsonResponse({ items: [{ id: '2.11.0-o1-native', version: '2.11.0', runtime: 'native', source: 'official' }], total: 1 })
    }
    if (u.pathname.endsWith('/engines')) {
      return jsonResponse({
        items: [{ id: '2.11.0-o1-node', version: '2.11.0', runtime: 'node', source: 'official', download_source: 'npmjs' }],
        total: 1, current: '',
      })
    }
    throw new Error('unexpected ' + url)
  }
  const p = await mountPanel({ fetchImpl })
  try {
    p.submitForm()
    for (let i = 0; i < 30 && !p.row('2.10.1-o1-node'); i++) await sleep(10)
    await p.flush(10)
    assert.ok(p.row('2.10.1-o1-node'), 'initial node catalog rendered')

    p.submitForm()
    await sleep(10)
    assert.deepEqual(catalogRequests, ['node', 'node'], 'second slow node catalog in flight')
    p.selectRuntime('native')
    await p.flush(10)
    assert.ok(p.helpText().includes('原生二进制'), 'help matches selected native runtime')
    assert.ok(!p.row('2.10.1-o1-node'), 'previous available rows cleared immediately even while busy')

    nodeCatalogGate.resolve()
    for (let i = 0; i < 40 && !p.text().includes('安装方式已更改'); i++) await sleep(10)
    await p.flush(10)
    assert.ok(p.text().includes('安装方式已更改'), 'runtimeChanged notice visible once busy clears')
    assert.ok(!p.row('2.11.0-o2-node'), 'late node catalog response must NOT overwrite available under native runtime')
    assert.ok(!p.text().includes('2.11.0-o2-node'), 'stale catalog id absent from rendered panel')
    assert.ok(!p.text().includes('已获取最新官方版本列表'), 'stale catalogFetched notice not shown')
    assert.deepEqual(catalogRequests, ['node', 'node'], 'changeRuntime does not auto-fetch catalog or duplicate requests')
  } finally {
    nodeCatalogGate.resolve()
    p.unmount()
  }
})

test('busy 刚置 true 而 select DOM 尚未 disabled 的同帧窗口，changeRuntime 也不被吞掉', async () => {
  const gate = deferred()
  let catalogCalls = 0
  const fetchImpl = async (url) => {
    const u = new URL(url, 'http://local')
    if (u.pathname.endsWith('/environment')) return jsonResponse(envPayload)
    if (u.pathname.endsWith('/catalog')) { catalogCalls += 1; await gate.promise; return jsonResponse({ items: [{ id: '2.10.1-o1-native', version: '2.10.1', runtime: 'native', source: 'official' }], total: 1 }) }
    if (u.pathname.endsWith('/engines')) return jsonResponse({ items: [], total: 0, current: null })
    throw new Error('unexpected ' + url)
  }
  const p = await mountPanel({ fetchImpl })
  try {
    // Same synchronous turn: submit handler sets busy=true, select :disabled DOM patch happens on next microtask
    p.submitForm()
    assert.equal(p.selectEl().props.disabled !== true, true, 'select DOM disabled prop not patched yet')
    p.selectRuntime('native')
    await p.flush(10)
    assert.equal(catalogCalls, 1, 'still only initial catalog request')
    gate.resolve()
    for (let i = 0; i < 40 && !p.text().includes('安装方式已更改'); i++) await sleep(10)
    await p.flush(10)
    assert.ok(p.helpText().includes('原生二进制'), 'native runtime kept')
    assert.ok(!p.text().includes('2.10.1-o1-native'), 'initial catalog for old runtime discarded')
    assert.ok(p.text().includes('安装方式已更改'), 'runtimeChanged notice not lost')
  } finally {
    gate.resolve()
    p.unmount()
  }
})

test('旧 catalog 失败晚到不污染已切换 runtime 的错误与提示', async () => {
  const gate = deferred()
  const fetchImpl = async (url) => {
    const u = new URL(url, 'http://local')
    if (u.pathname.endsWith('/environment')) return jsonResponse(envPayload)
    if (u.pathname.endsWith('/catalog')) { await gate.promise; return jsonResponse({ error: 'network down' }, 502) }
    if (u.pathname.endsWith('/engines')) return jsonResponse({ items: [], total: 0, current: null })
    throw new Error('unexpected ' + url)
  }
  const p = await mountPanel({ fetchImpl })
  try {
    p.submitForm()
    await sleep(5)
    p.selectRuntime('native')
    gate.resolve()
    await p.flush(20)
    assert.ok(!p.text().includes('暂时无法获取官方版本目录'), 'stale catalog error suppressed after runtime changed')
    assert.ok(p.text().includes('安装方式已更改'))
  } finally {
    gate.resolve()
    p.unmount()
  }
})

test('安装列表刷新严格串行，不并发请求也不乱序覆盖', async () => {
  let inFlight = 0, maxInFlight = 0, seq = 0
  const gates = []
  const fetchImpl = async (url) => {
    const u = new URL(url, 'http://local')
    if (u.pathname.endsWith('/environment')) return jsonResponse(envPayload)
    if (u.pathname.endsWith('/engines')) {
      const mySeq = ++seq
      inFlight += 1
      maxInFlight = Math.max(maxInFlight, inFlight)
      if (mySeq <= 2) {
        const d = deferred()
        gates.push(d)
        await d.promise
      }
      inFlight -= 1
      return jsonResponse({
        items: [{ id: `2.10.${mySeq}-o1-node`, version: `2.10.${mySeq}`, runtime: 'node', source: 'official' }],
        total: 1, current: '',
      })
    }
    throw new Error('unexpected ' + url)
  }
  const p = await mountPanel({ fetchImpl, settle: false })
  try {
    await p.flush(10)
    // initial reload refresh (#1) is gated; change runtime twice while busy
    assert.ok(inFlight >= 1)
    p.selectRuntime('native')
    p.selectRuntime('node')
    await p.flush(10)
    assert.equal(inFlight, 1, 'second refresh never overlaps in-flight refresh')
    gates[0].resolve()
    await p.flush(10)
    gates[1]?.resolve()
    for (let i = 0; i < 30 && gates.length < 2 && i < 10; i++) await p.flush(10)
    for (const g of gates) g.resolve()
    await p.flush(30)
    assert.equal(maxInFlight, 1, 'installed list requests strictly serialized')
    assert.ok(p.row('2.10.' + seq + '-o1-node') || p.text().includes(`2.10.${seq}-o1-node`), 'latest completed refresh wins')
  } finally {
    for (const g of gates) g.resolve()
    p.unmount()
  }
})
