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
