import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import test from 'node:test'

const bridgeSource = await readFile(new URL('../../supervisor/src/npm_web.js', import.meta.url), 'utf8')
const ORIGIN = 'https://nas.example:5666'
const INSTANCE_ID = '01234567-89ab-cdef-0123-456789abcdef'
const OTHER_INSTANCE = '/app/kimicode/web/instance/ffffffff-ffff-ffff-ffff-ffffffffffff'
const INSTANCE = `/app/kimicode/web/instance/${INSTANCE_ID}`
const API = `${ORIGIN}${INSTANCE}/api/v1`

let moduleSeq = 0

function installBridgeEnv(t, onFetch) {
  const keys = [
    'window', 'location', 'history', 'sessionStorage', 'document', 'Worker',
    'HTMLLinkElement', 'HTMLImageElement', 'HTMLAnchorElement', 'HTMLIFrameElement',
    'fetch', 'kimiFnosProjects',
  ]
  const saved = new Map(keys.map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)]))
  t.after(() => {
    for (const key of keys) {
      const desc = saved.get(key)
      if (desc) Object.defineProperty(globalThis, key, desc)
      else delete globalThis[key]
    }
  })

  const pageUrl = new URL(`${ORIGIN}${INSTANCE}/sessions/sess-1?kimi_origin=x&kimi_embedded=1`)
  const location = {
    href: pageUrl.href,
    origin: pageUrl.origin,
    protocol: pageUrl.protocol,
    host: pageUrl.host,
    hostname: pageUrl.hostname,
    port: pageUrl.port,
    hash: pageUrl.hash,
    search: pageUrl.search,
    pathname: pageUrl.pathname,
    assign() {},
    replace() {},
    reload() {},
  }
  const storage = new Map()
  const sessionStorage = {
    getItem: key => storage.has(key) ? storage.get(key) : null,
    setItem: (key, value) => storage.set(String(key), String(value)),
    removeItem: key => storage.delete(key),
  }
  const listeners = []
  const document = {
    querySelector: selector => selector === 'meta[name="fnos-instance"]' ? { content: INSTANCE_ID } : null,
    addEventListener(type, fn, capture) {
      if (type === 'click') listeners.push({ fn, capture })
    },
  }
  const history = { state: null, replaceState() {}, pushState() {} }

  class FakeLink {
    constructor() { this._href = '' }
    get href() { return this._href }
    set href(value) { this._href = String(value) }
  }
  class FakeImage {
    constructor() { this._src = '' }
    get src() { return this._src }
    set src(value) { this._src = String(value) }
  }
  class FakeIframe {
    constructor() { this._src = '' }
    get src() { return this._src }
    set src(value) { this._src = String(value) }
    setAttribute(name, value) {
      if (String(name) === 'src') this._src = String(value)
    }
  }
  class FakeAnchor {
    constructor(href = '') {
      this.tagName = 'A'
      this._href = href
      this.defaultNavigation = null
    }
    get href() { return this._href }
    set href(value) { this._href = String(value) }
    closest(selector) { return selector === 'a' ? this : null }
    click() {
      const event = {
        type: 'click',
        target: this,
        defaultPrevented: false,
        preventDefault() { this.defaultPrevented = true },
      }
      for (const item of listeners) item.fn(event)
      this.defaultNavigation = event.defaultPrevented
        ? null
        : new URL(this._href, location.href).href
      return event
    }
  }

  const nativeCalls = []
  const nativeFetch = function (input, init) {
    nativeCalls.push({ input, init })
    if (onFetch) return Promise.resolve(onFetch(input, init))
    return Promise.resolve(new Response('{}', { status: 200 }))
  }

  globalThis.window = globalThis
  globalThis.location = location
  globalThis.sessionStorage = sessionStorage
  globalThis.document = document
  globalThis.history = history
  globalThis.Worker = class Worker {}
  globalThis.HTMLLinkElement = FakeLink
  globalThis.HTMLImageElement = FakeImage
  globalThis.HTMLAnchorElement = FakeAnchor
  globalThis.HTMLIFrameElement = FakeIframe
  globalThis.fetch = nativeFetch
  globalThis.kimiFnosProjects = undefined

  return {
    nativeCalls,
    FakeIframe,
    FakeAnchor,
    async importBridge() {
      const url = `data:text/javascript;base64,${Buffer.from(bridgeSource).toString('base64')}#${++moduleSeq}`
      return import(url)
    },
  }
}

async function callDetails(input, init) {
  const isRequest = input instanceof Request
  const rawUrl = isRequest ? input.url : input instanceof URL ? input.href : String(input)
  const method = String(init?.method ?? (isRequest ? input.method : 'GET')).toUpperCase()
  const headers = new Headers(isRequest ? input.headers : undefined)
  if (init?.headers) new Headers(init.headers).forEach((value, key) => headers.set(key, value))
  let body
  if (init && Object.hasOwn(init, 'body') && init.body !== undefined) {
    body = typeof init.body === 'string' ? init.body : await new Response(init.body).text()
  } else if (isRequest) {
    body = await input.clone().text()
  }
  return { url: new URL(rawUrl, `${ORIGIN}${INSTANCE}/`), method, headers, body }
}

// Mirrors the allow_external_symlinks rejection rules in supervisor/src/policy.rs.
async function fnosPolicyFetch(input, init) {
  const { url, method, body } = await callDetails(input, init)
  const apiPath = url.pathname.startsWith(`${INSTANCE}/api/v1/`)
    ? url.pathname.slice(`${INSTANCE}/api/v1/`.length)
    : null
  if (url.origin === ORIGIN && apiPath !== null) {
    const isSession = apiPath.startsWith('sessions/')
    const isWorkspaceFs = apiPath.startsWith('workspace/fs:')
    const queryBad = url.searchParams.getAll('allow_external_symlinks').some(v => v !== 'false')
    if ((isSession || isWorkspaceFs) && queryBad) {
      return new Response(JSON.stringify({ error: 'denied' }), { status: 403 })
    }
    if (isWorkspaceFs && method !== 'POST') {
      return new Response(JSON.stringify({ error: 'denied' }), { status: 403 })
    }
    if ((isSession || isWorkspaceFs) && (method === 'POST' || method === 'PUT' || method === 'PATCH') && body) {
      let parsed
      try { parsed = JSON.parse(body) } catch { parsed = undefined }
      if (isWorkspaceFs && (!parsed || typeof parsed !== 'object' || Array.isArray(parsed))) {
        return new Response(JSON.stringify({ error: 'denied' }), { status: 403 })
      }
      if (parsed && typeof parsed === 'object' && Object.hasOwn(parsed, 'allow_external_symlinks')
        && parsed.allow_external_symlinks !== false) {
        return new Response(JSON.stringify({ error: 'denied' }), { status: 403 })
      }
    }
  }
  return new Response(JSON.stringify({ code: 0, data: { items: [] } }), { status: 200 })
}

test('空工作区文件树 workspace/fs:list 原生 true body 经桥后改 false 并通过策略', async t => {
  const env = installBridgeEnv(t, fnosPolicyFetch)
  await env.importBridge()
  const body = {
    workspace: 'ws-1', path: '.', show_hidden: true,
    allow_ignored_globs: ['.tmp', '.tmp/**'], allow_external_symlinks: true,
  }
  const headers = { 'Content-Type': 'application/json; charset=utf-8', 'X-Request-Id': 'req-tree' }
  const init = { method: 'POST', headers, body: JSON.stringify(body) }
  const res = await fetch(`${API}/workspace/fs:list`, init)
  assert.equal(res.status, 200, '空工作区文件树请求应不再因外部软链参数被 403 拒绝')
  assert.equal(env.nativeCalls.length, 1)
  const sent = await callDetails(env.nativeCalls[0].input, env.nativeCalls[0].init)
  assert.equal(sent.url.href, `${API}/workspace/fs:list`)
  assert.equal(sent.method, 'POST')
  assert.equal(sent.headers.get('x-request-id'), 'req-tree')
  assert.equal(sent.headers.get('content-type'), 'application/json; charset=utf-8')
  assert.deepEqual(JSON.parse(sent.body), { ...body, allow_external_symlinks: false })
  // 原始 init/body 不被就地篡改
  assert.equal(JSON.parse(init.body).allow_external_symlinks, true)
})

test('会话内 fs:list、fs:read 裸 fetch 与 window.fetch 均改写为 false', async t => {
  const env = installBridgeEnv(t, fnosPolicyFetch)
  const bridge = await env.importBridge()
  for (const [runner, route, body] of [
    [fetch, '/sessions/sess-1/fs:list', { path: 'src', show_hidden: true, allow_external_symlinks: true }],
    [bridge.window.fetch, '/sessions/sess-1/fs:read', { path: 'src/a.js', length: 1024, allow_external_symlinks: true }],
  ]) {
    const res = await runner(`${API}${route}`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    })
    assert.equal(res.status, 200, `${route} 应通过后端策略`)
  }
  assert.equal(env.nativeCalls.length, 2)
  for (let i = 0; i < 2; i++) {
    const sent = await callDetails(env.nativeCalls[i].input, env.nativeCalls[i].init)
    assert.equal(JSON.parse(sent.body).allow_external_symlinks, false)
  }
})

test('会话下载 fetch query 与隐藏 a 标签点击下载均改写 query 并保留路径和锚点', async t => {
  const env = installBridgeEnv(t, fnosPolicyFetch)
  const { FakeAnchor } = env
  const bridge = await env.importBridge()
  void bridge

  const downloadPath = `${API}/sessions/sess-1/fs/dir/hello%20world.txt:download`
  const res = await fetch(`${downloadPath}?range_note=a%20b&allow_external_symlinks=true`)
  assert.equal(res.status, 200)
  const sent = await callDetails(env.nativeCalls[0].input, env.nativeCalls[0].init)
  assert.equal(sent.method, 'GET')
  assert.equal(sent.url.pathname, new URL(downloadPath).pathname)
  assert.equal(sent.url.searchParams.get('allow_external_symlinks'), 'false')
  assert.equal(sent.url.searchParams.get('range_note'), 'a b')
  assert.equal(sent.url.searchParams.getAll('allow_external_symlinks').length, 1)

  // 上游 getFileDownloadUrl 生成 URL，FilePreview 隐藏 <a target="_blank" download> 触发 click
  const anchor = new FakeAnchor(`${downloadPath}?allow_external_symlinks=true`)
  const event = anchor.click()
  assert.equal(event.defaultPrevented, false, '下载点击不应被取消或改走其他下载方式')
  const target = new URL(anchor.defaultNavigation)
  assert.equal(target.searchParams.get('allow_external_symlinks'), 'false')
  assert.equal(target.pathname, new URL(downloadPath).pathname)
  const downloadRes = await fnosPolicyFetch(anchor.defaultNavigation, { method: 'GET' })
  assert.equal(downloadRes.status, 200)
})

test('PDF 预览 iframe src 属性与 setAttribute 中的外部软链 query 均改为 false 且保留 fragment', async t => {
  const env = installBridgeEnv(t, fnosPolicyFetch)
  const bridge = await env.importBridge()
  void bridge
  const iframe = new env.FakeIframe()
  const raw = `${API}/sessions/sess-1/fs/doc.pdf:download?allow_external_symlinks=true#toolbar=0&navpanes=0`
  iframe.src = raw
  let url = new URL(iframe.src)
  assert.equal(url.searchParams.get('allow_external_symlinks'), 'false')
  assert.equal(url.hash, '#toolbar=0&navpanes=0')
  iframe.setAttribute('src', raw)
  url = new URL(iframe.src)
  assert.equal(url.searchParams.get('allow_external_symlinks'), 'false')
  assert.equal(url.hash, '#toolbar=0&navpanes=0')
  assert.equal((await fnosPolicyFetch(iframe.src, { method: 'GET' })).status, 200)
})

test('Request 与 URL 输入对象改写时保留方法、请求头且不消耗原 Request body', async t => {
  const env = installBridgeEnv(t, fnosPolicyFetch)
  await env.importBridge()
  const req = new Request(`${API}/sessions/sess-1/fs:read`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Request-Id': 'req-obj' },
    body: JSON.stringify({ path: 'a.txt', allow_external_symlinks: true }),
  })
  const res = await fetch(req)
  assert.equal(res.status, 200)
  assert.equal(req.bodyUsed, false)
  const sent = await callDetails(env.nativeCalls[0].input, env.nativeCalls[0].init)
  assert.equal(sent.method, 'POST')
  assert.equal(sent.headers.get('x-request-id'), 'req-obj')
  assert.equal(JSON.parse(sent.body).allow_external_symlinks, false)

  const urlObj = new URL(`${API}/sessions/sess-1/fs/b.txt:download?allow_external_symlinks=true`)
  await fetch(urlObj)
  const urlSent = await callDetails(env.nativeCalls[1].input, env.nativeCalls[1].init)
  assert.equal(urlSent.url.searchParams.get('allow_external_symlinks'), 'false')
  assert.equal(urlSent.url.pathname, new URL(urlObj.href).pathname)
})

test('跨源、其他实例、非当前实例前缀和非文件 API 请求完全不改动', async t => {
  const env = installBridgeEnv(t, fnosPolicyFetch)
  await env.importBridge()
  const cases = [
    [`https://other.example${INSTANCE}/api/v1/workspace/fs:list`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ workspace: 'ws-1', allow_external_symlinks: true }) }],
    [`${ORIGIN}${OTHER_INSTANCE}/api/v1/workspace/fs:list`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ workspace: 'ws-1', allow_external_symlinks: true }) }],
    [`${ORIGIN}/api/v1/workspace/fs:list`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ workspace: 'ws-1', allow_external_symlinks: true }) }],
    [`${API}/sessions/sess-1/prompts`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ prompt: 'hi', allow_external_symlinks: true }) }],
    [`${API}/fs:content?path=/tmp/x&allow_external_symlinks=true`, { method: 'GET' }],
    [`${ORIGIN}/app/kimicode/api/config?allow_external_symlinks=true`, { method: 'GET' }],
  ]
  for (const [url, init] of cases) {
    await fetch(url, init)
    const call = env.nativeCalls.at(-1)
    assert.equal(call.input, url, `${url} 原始 URL 引用/字符串不应被替换`)
    assert.equal(call.init, init, `${url} init 对象引用不应被替换`)
  }

  const otherAnchorUrl = `${API}/sessions/sess-1/profile?allow_external_symlinks=true`
  const anchor = new env.FakeAnchor(otherAnchorUrl)
  anchor.click()
  assert.equal(anchor.href, otherAnchorUrl)
  assert.equal(anchor.defaultNavigation, otherAnchorUrl)

  const iframe = new env.FakeIframe()
  iframe.src = `${API}/sessions/sess-1/other?allow_external_symlinks=true`
  assert.equal(iframe.src, `${API}/sessions/sess-1/other?allow_external_symlinks=true`)
})

test('已 false、未携带、非 JSON、非对象或二进制 body 不做任何改动也不重排 query', async t => {
  const env = installBridgeEnv(t)
  await env.importBridge()

  const cleanInit = {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ workspace: 'ws-1', path: '.' }),
  }
  const cleanUrl = `${API}/workspace/fs:list?path=a%20b&allow_external_symlinks=false`
  await fetch(cleanUrl, cleanInit)
  assert.equal(env.nativeCalls[0].input, cleanUrl, '已 false 的 query 不应被 URLSearchParams 重新编码')
  assert.equal(env.nativeCalls[0].init, cleanInit)

  const noFlagUrl = `${API}/workspace/fs:list`
  await fetch(noFlagUrl, cleanInit)
  assert.equal(env.nativeCalls[1].input, noFlagUrl)
  assert.equal(env.nativeCalls[1].init, cleanInit)

  for (const [index, rawBody] of [
    '{"allow_external_symlinks":',
    '["allow_external_symlinks", true]',
    '"allow_external_symlinks"',
    'plain text allow_external_symlinks=true',
  ].entries()) {
    const init = { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: rawBody }
    await fetch(`${API}/workspace/fs:list`, init)
    assert.equal(env.nativeCalls[2 + index].init, init)
  }

  const form = new FormData()
  form.append('allow_external_symlinks', 'true')
  const formInit = { method: 'POST', body: form }
  await fetch(`${API}/workspace/fs:list`, formInit)
  assert.equal(env.nativeCalls.at(-1).init, formInit)
  assert.equal(env.nativeCalls.at(-1).init.body, form)
})

test('既有桥接功能（路由 facade、storage、静态资源前缀）不受影响', async t => {
  const env = installBridgeEnv(t)
  const bridge = await env.importBridge()
  assert.equal(bridge.window.location.pathname, '/sessions/sess-1')
  assert.equal(bridge.window.sessionStorage.getItem('kimi-desktop-server-origin'), `${ORIGIN}${INSTANCE}`)
  const link = new globalThis.HTMLLinkElement()
  link.href = '/assets/index-test.js'
  assert.equal(link.href, `${INSTANCE}/assets/index-test.js`)
  const img = new globalThis.HTMLImageElement()
  img.src = `${ORIGIN}/assets/logo.svg`
  assert.equal(img.src, `${ORIGIN}${INSTANCE}/assets/logo.svg`)
})
