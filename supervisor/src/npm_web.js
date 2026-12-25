// ES module bindings for the packaged Web client. The real page URL always stays
// under the fnOS gateway, including during hydration, popstate and session reload.
const base = '/app/kimicode/web'
const id = document.querySelector('meta[name="fnos-instance"]')?.content
if (!id || !/^[0-9a-f-]+$/.test(id)) throw new Error('工作台实例无效，请刷新页面。')
const instance = `${base}/instance/${id}`
const endpoint = location.origin + instance
await window.kimiFnosProjects?.ready
const url = new URL(location.href)
for (const key of ['kimi_origin', 'kimi_embedded']) url.searchParams.delete(key)
if (url.href !== location.href) history.replaceState(history.state, '', url)

// Preserve native receivers for Web IDL methods (including listener removal).
function scoped(target, overrides) {
  return new Proxy(target, {
    get(object, key) {
      if (Object.hasOwn(overrides, key)) return overrides[key]
      const value = Reflect.get(object, key, object)
      return typeof value === 'function' && typeof key === 'string' && /^[a-z]/.test(key)
        ? value.bind(object) : value
    },
  })
}

function publicUrl(value) {
  if (value == null) return value
  const target = new URL(value, location.href)
  if (target.origin === location.origin && !target.pathname.startsWith(`${base}/`)) {
    target.pathname = base + target.pathname
  }
  return target.href
}

// Use a plain facade here. Native Location methods are non-configurable.
const appLocation = {
  get href() { return location.href },
  get origin() { return location.origin },
  get protocol() { return location.protocol },
  get host() { return location.host },
  get hostname() { return location.hostname },
  get port() { return location.port },
  get hash() { return location.hash },
  get search() {
    const params = new URLSearchParams(location.search)
    params.delete('kimi_origin')
    params.delete('kimi_embedded')
    return params.size ? '?' + params : ''
  },
  get pathname() {
    const path = location.pathname.slice(base.length)
    return path.replace(/^\/instance\/[0-9a-f-]+\//, '/').replace(/^\/index\.html$/, '/') || '/'
  },
  assign: value => location.assign(publicUrl(value)),
  replace: value => location.replace(publicUrl(value)),
  reload: () => location.reload(),
  toString: () => location.href,
}
const appHistory = scoped(history, {
  replaceState: (state, title, value) => history.replaceState(state, title, publicUrl(value)),
  pushState: (state, title, value) => history.pushState(state, title, publicUrl(value)),
})
// The upstream server selector reads this key. Never inherit another tab's
// server, a caller-supplied URL, or a previous installation's instance.
const appStorage = scoped(sessionStorage, {
  getItem: key => key === 'kimi-desktop-server-origin' ? endpoint : sessionStorage.getItem(key),
})

// Upstream fs:list/fs:read/download send allow_external_symlinks=true while fnOS policy only
// accepts false. Bare fetch() calls inside the entry module resolve to globalThis.fetch.
const apiPrefix = `${instance}/api/v1/`
function isFsPath(pathname) {
  if (!pathname.startsWith(apiPrefix)) return false
  const rest = pathname.slice(apiPrefix.length)
  if (rest.startsWith('workspace/fs:')) return true
  if (!rest.startsWith('sessions/')) return false
  const tail = rest.slice('sessions/'.length)
  const slash = tail.indexOf('/')
  if (slash <= 0) return false
  const sessionFs = tail.slice(slash + 1)
  return sessionFs.startsWith('fs:') || sessionFs.startsWith('fs/')
}
function fsTarget(value) {
  try {
    const target = new URL(String(value), location.href)
    return target.origin === location.origin && isFsPath(target.pathname) ? target : null
  } catch { return null }
}
function fsUrl(value) {
  const target = fsTarget(value)
  if (!target || !target.searchParams.getAll('allow_external_symlinks').some(item => item !== 'false')) return null
  target.searchParams.set('allow_external_symlinks', 'false')
  return target.href
}
function fsJsonBody(text) {
  if (typeof text !== 'string' || !text.includes('allow_external_symlinks')) return undefined
  let value
  try { value = JSON.parse(text) } catch { return undefined }
  if (!value || typeof value !== 'object' || Array.isArray(value)) return undefined
  if (!Object.hasOwn(value, 'allow_external_symlinks') || value.allow_external_symlinks === false) return undefined
  return JSON.stringify({ ...value, allow_external_symlinks: false })
}
const nativeFetch = globalThis.fetch
async function scopedFetch(input, init) {
  const rawUrl = typeof input === 'string' || input instanceof URL ? String(input) : input?.url
  const target = typeof rawUrl === 'string' ? fsTarget(rawUrl) : null
  const nextUrl = target ? fsUrl(target.href) : null
  const method = String(init?.method ?? input?.method ?? 'GET').toUpperCase()
  let nextInit = init
  if (target && (method === 'POST' || method === 'PUT' || method === 'PATCH')) {
    let text
    if (typeof init?.body === 'string') text = init.body
    else if (init?.body == null && typeof input?.clone === 'function' && typeof input?.url === 'string') {
      try { text = await input.clone().text() } catch { text = undefined }
    }
    const body = fsJsonBody(text)
    if (body !== undefined) nextInit = { ...init, body }
  }
  if (nextUrl === null && nextInit === init) return Reflect.apply(nativeFetch, globalThis, [input, init])
  if (typeof Request !== 'undefined' && input instanceof Request) {
    const nextInput = nextUrl === null ? input : new Request(nextUrl, input)
    return Reflect.apply(nativeFetch, globalThis, [nextInput, nextInit])
  }
  return Reflect.apply(nativeFetch, globalThis, [nextUrl ?? input, nextInit])
}
globalThis.fetch = scopedFetch

// Hidden <a download> clicks and PDF <iframe src> bypass fetch and navigate directly.
document.addEventListener('click', event => {
  const target = event.target
  const anchor = target instanceof HTMLAnchorElement ? target : target?.closest?.('a')
  if (!anchor) return
  const next = fsUrl(anchor.href)
  if (next !== null) anchor.href = next
}, true)
const iframeSrc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, 'src')
if (iframeSrc?.set) {
  Object.defineProperty(HTMLIFrameElement.prototype, 'src', {
    ...iframeSrc,
    set(value) { iframeSrc.set.call(this, fsUrl(value) ?? value) },
  })
}
const iframeSetAttribute = HTMLIFrameElement.prototype.setAttribute
HTMLIFrameElement.prototype.setAttribute = function (name, value) {
  return iframeSetAttribute.call(this, name, String(name).toLowerCase() === 'src' ? fsUrl(value) ?? value : value)
}

const appWindow = scoped(window, {
  location: appLocation,
  history: appHistory,
  sessionStorage: appStorage,
  get kimiDesktop() { return window.kimiFnosProjects?.directoryPicker },
})

function asset(value) {
  const path = String(value)
  if (path.startsWith('/assets/')) return instance + path
  if (path.startsWith(location.origin + '/assets/')) return endpoint + path.slice(location.origin.length)
  return value
}
class AppWorker extends Worker {
  constructor(path, options) { super(asset(path), options) }
}
// Vite creates lazy stylesheet links before appending them. Adjust the setter
// synchronously so the browser never starts a request at the gateway root.
for (const [type, key] of [[HTMLLinkElement, 'href'], [HTMLImageElement, 'src']]) {
  const descriptor = Object.getOwnPropertyDescriptor(type.prototype, key)
  Object.defineProperty(type.prototype, key, {
    ...descriptor,
    set(value) { descriptor.set.call(this, asset(value)) },
  })
}
export { appWindow as window, appLocation as location, appHistory as history, AppWorker as Worker }
