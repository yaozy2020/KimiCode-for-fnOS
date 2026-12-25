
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

test('o2 与旧 o1 标签文案简洁准确，词典键一致且旧项不臆断秒数', () => {
  assert.deepEqual(Object.keys(en).sort(), Object.keys(zhCN).sort())
  assert.match(zhCN['engines.meta.o2Node'], /60/)
  assert.match(en['engines.meta.o2Node'], /60/)
  assert.doesNotMatch(zhCN['engines.meta.o1Legacy'] + en['engines.meta.o1Legacy'], /[0-9]|秒|second/i)
  assert.match(zhCN['engines.form.helpNode'], /o2-node.*60 秒/)
  assert.match(zhCN['engines.form.helpNode'], /2\.11\.0-o1-node/)
  assert.match(en['engines.form.helpNode'], /60s/)
})

for (const outcome of ['published', 'failed', 'unmount']) {
  test(`网关 504 后只读确认下载结果，不重发安装请求 (${outcome})`, async () => {
    const release = { id: '2.11.0-o2-node', version: '2.11.0', runtime: 'node' }
    let posts = 0, reads = 0, tick
    const fetchImpl = async (url, init) => {
      const path = new URL(url, 'http://local').pathname
      if (init.method === 'POST') posts++
      if (path.endsWith('/environment')) return jsonResponse(envPayload)
      if (path.endsWith('/catalog')) return jsonResponse({ items: [release], total: 1 })
      if (path.endsWith('/download')) return new Response('Gateway Timeout', { status: 504 })
      assert.ok(path.endsWith('/engines'))
      const downloading = posts && ++reads === 1 ? release.id : null
      const items = reads > 1 && outcome === 'published' ? [release] : []
      return jsonResponse({ current: null, items, total: items.length, downloading })
    }
    const p = await mountPanel({ fetchImpl, props: { service: 'stopped', hasProjects: true, autostart: true } })
    const original = window.setTimeout
    window.setTimeout = (fn, ms) => ms === 5000 ? (tick = fn, 0) : original(fn, ms)
    try {
      p.clickRowButton(release.id, '下载')
      await p.flush()
      assert.match(p.text(), /正在确认/)
      assert.equal(reads, 1)
      if (outcome === 'unmount') p.unmount()
      tick()
      await p.flush()
      assert.equal(posts, 1)
      if (outcome === 'unmount') assert.equal(reads, 1)
      else if (outcome === 'published') assert.match(p.text(), /启用此版本/)
      else assert.match(p.text(), /无法确认安装结果/)
    } finally {
      if (outcome !== 'unmount') p.unmount()
    }
  })
}

test('保留 2.11.0-o1-node 原条目，手动下载并切换 2.11.0-o2-node', async () => {
  const state = {
    current: '2.11.0-o1-node',
    installed: [
      { id: '2.11.0-o1-node', version: '2.11.0', runtime: 'node', source: 'official', adaptation: 'fnos-worktree-v1', download_source: 'npmjs' },
    ],
    requests: [],
  }
  const fetchImpl = async (url, init = {}) => {
    state.requests.push({ url, method: init.method || 'GET', body: init.body ? JSON.parse(init.body) : null })
    const path = new URL(url, 'http://local').pathname
    if (path.endsWith('/environment')) return jsonResponse(envPayload)
    if (path.endsWith('/catalog')) {
      assert.match(url, /runtime=node/)
      return jsonResponse({ items: [{ id: '2.11.0-o2-node', version: '2.11.0', runtime: 'node', source: 'official' }], total: 1 })
    }
    if (path.endsWith('/download')) {
      const body = JSON.parse(init.body)
      state.installed.push({ id: body.id, version: '2.11.0', runtime: 'node', source: 'official', adaptation: 'fnos-worktree-v1', download_source: body.download_source })
      return jsonResponse(state.installed[state.installed.length - 1])
    }
    if (path.endsWith('/select')) {
      state.current = JSON.parse(init.body).id
      return jsonResponse({ ok: true })
    }
    if (path.endsWith('/engines')) {
      return jsonResponse({ items: state.installed, total: state.installed.length, current: state.current })
    }
    throw new Error('unexpected request ' + url)
  }
  const p = await mountPanel({ fetchImpl, props: { service: 'stopped', hasProjects: true, autostart: true } })
  try {
    for (let i = 0; i < 20 && !p.row('2.11.0-o2-node'); i++) await sleep(10)
    await p.flush()
    assert.ok(p.row('2.11.0-o1-node'), 'legacy o1 row kept')
    assert.ok(p.row('2.11.0-o2-node'), 'catalog o2 row present')

    const legacyMeta = findAll(p.row('2.11.0-o1-node'), n => n.props?.class === 'release-meta')[0]
    assert.ok(textOf(legacyMeta).includes('旧适配 · 原条目保留'))
    assert.doesNotMatch(textOf(findAll(legacyMeta, n => n.tag === 'span').pop()), /60|秒/)
    const worktreeSpan = findAll(p.row('2.11.0-o1-node'), n => n.tag === 'span' && textOf(n) === '已适配 Worktree')
    assert.equal(worktreeSpan.length, 1, 'existing exact worktree label unchanged')

    const o2Meta = findAll(p.row('2.11.0-o2-node'), n => n.props?.class === 'release-meta')[0]
    assert.ok(textOf(o2Meta).includes('新适配 · 执行器握手最长 60 秒'))
    assert.match(p.helpText(), /60 秒/)
    assert.match(p.helpText(), /2\.11\.0-o1-node/)

    p.clickRowButton('2.11.0-o2-node', '下载')
    for (let i = 0; i < 30 && !p.row('2.11.0-o2-node-basic') && !findAll(p.row('2.11.0-o2-node'), n => n.tag === 'button' && textOf(n) === '切换到此版本').length; i++) await sleep(10)
    await p.flush()
    const downloadCall = state.requests.find(r => r.url.endsWith('/download'))
    assert.deepEqual(downloadCall.body, { id: '2.11.0-o2-node', download_source: 'npmjs' })
    assert.ok(p.row('2.11.0-o1-node'), 'original o1 row still present after o2 download')
    assert.ok(findAll(p.row('2.11.0-o1-node'), n => n.tag === 'span' && textOf(n) === '使用中').length === 1)

    p.clickRowButton('2.11.0-o2-node', '切换到此版本')
    for (let i = 0; i < 30 && state.current !== '2.11.0-o2-node'; i++) await sleep(10)
    await p.flush()
    const selectCall = state.requests.find(r => r.url.endsWith('/select'))
    assert.deepEqual(selectCall.body, { id: '2.11.0-o2-node' })
    assert.equal(state.current, '2.11.0-o2-node')
    assert.ok(p.row('2.11.0-o1-node'), 'o1 still installed after switching to o2')
    assert.ok(!state.requests.some(r => r.url.endsWith('/remove')), 'o1 was never removed')
  } finally {
    p.unmount()
  }
})

test('o2 锚点缺失回退 -basic 时仍标 60 秒且不误标非精确 id，英文标签正确', async () => {
  const installed = []
  let basicMode = true
  const fetchImpl = async (url, init = {}) => {
    const path = new URL(url, 'http://local').pathname
    if (path.endsWith('/environment')) return jsonResponse(envPayload)
    if (path.endsWith('/catalog')) {
      return jsonResponse({ items: [
        { id: '2.11.0-o2-node', version: '2.11.0', runtime: 'node', source: 'official' },
        { id: '2.10.1-o2-node', version: '2.10.1', runtime: 'node', source: 'official' },
      ], total: 2 })
    }
    if (path.endsWith('/download')) {
      const body = JSON.parse(init.body)
      if (body.id === '2.10.1-o2-node') throw new Error('should not download invalid o2 id')
      const entry = { id: '2.11.0-o2-node-basic', version: '2.11.0', runtime: 'node', source: 'official', download_source: body.download_source }
      installed.push(entry)
      return jsonResponse(entry)
    }
    if (path.endsWith('/engines')) return jsonResponse({ items: installed, total: installed.length, current: '' })
    throw new Error('unexpected ' + url)
  }
  const p = await mountPanel({ fetchImpl, locale: 'en' })
  try {
    await p.submitForm()
    for (let i = 0; i < 20 && !p.row('2.11.0-o2-node'); i++) await sleep(10)
    await p.flush()
    const o2Meta = findAll(p.row('2.11.0-o2-node'), n => n.props?.class === 'release-meta')[0]
    assert.ok(textOf(o2Meta).includes('New adaptation · executor handshake up to 60s'))
    const otherMeta = findAll(p.row('2.10.1-o2-node'), n => n.props?.class === 'release-meta')[0]
    assert.ok(!textOf(otherMeta).includes('New adaptation'), 'non-2.11.0 id is not tagged as o2')

    p.clickRowButton('2.11.0-o2-node', 'Download')
    for (let i = 0; i < 30 && !p.row('2.11.0-o2-node-basic'); i++) await sleep(10)
    await p.flush()
    assert.ok(!p.row('2.11.0-o2-node'), 'requested id replaced by -basic result')
    assert.ok(p.row('2.11.0-o2-node-basic'), 'basic row added')
    const basicRowText = textOf(p.row('2.11.0-o2-node-basic'))
    assert.ok(basicRowText.includes('Basic mode · no Worktree'))
    assert.ok(basicRowText.includes('New adaptation · executor handshake up to 60s'))
  } finally {
    p.unmount()
  }
})
