const stateKey = 'kimicode-fnos.project-authorization'
const base = import.meta.env.BASE_URL

type Method = 'pickSharedFile' | 'authorizeSharedFile'

export function authorizeProject(path?: string): void {
  // Use the fnOS shared authorization route directly so the page also works outside the host SDK.
  const state = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
  const method: Method = path ? 'authorizeSharedFile' : 'pickSharedFile'
  const url = new URL(path ? '/app-auth/authorize-shared-file' : '/app-auth/pick-shared-file', location.origin)
  url.searchParams.set('appName', 'kimicode-fnos')
  url.searchParams.set('redirectUri', new URL(`${base}index.html`, location.origin).href)
  url.searchParams.set('state', state)
  url.searchParams.set('sidebarGroup', 'myFiles,otherShare,favorites')
  if (path) url.searchParams.set('path', path)
  sessionStorage.setItem(stateKey, JSON.stringify({ state, method, path, time: Date.now() }))
  location.assign(url.href)
}

export function readProjectAuthorization(): { paths: string[]; error: string } | null {
  const url = new URL(location.href)
  const method = url.searchParams.get('method')
  if (method !== 'pickSharedFile' && method !== 'authorizeSharedFile') return null

  const params = new URLSearchParams(url.search)
  for (const name of ['method', 'state', 'status', 'appName', 'error', 'path']) url.searchParams.delete(name)
  history.replaceState(history.state, '', url)
  try {
    const raw = sessionStorage.getItem(stateKey)
    sessionStorage.removeItem(stateKey)
    const pending = raw ? JSON.parse(raw) : null
    if (!pending || Date.now() - pending.time > 10 * 60_000 || !pending.state || pending.state !== params.get('state')
      || pending.method !== method || params.get('appName') !== 'kimicode-fnos') {
      throw new Error('无法校验飞牛目录授权结果，请重新选择目录或手动输入路径。')
    }
    if (params.get('status') !== 'success') {
      throw new Error(params.get('error') === 'access_denied'
        ? '目录授权被拒绝，请确认飞牛管理员身份与应用目录访问权限。'
        : '目录授权未完成，请重新选择目录或手动输入路径。')
    }
    const result: unknown = JSON.parse(params.get('path') || JSON.stringify(pending.path ? [pending.path] : []))
    const paths = Array.isArray(result) ? result.filter((path): path is string => typeof path === 'string' && path.startsWith('/')) : []
    if (!paths.length) throw new Error('未获取到有效目录路径，请手动输入 NAS 绝对路径。')
    return { paths, error: '' }
  } catch (error) {
    return { paths: [], error: error instanceof SyntaxError || !(error instanceof Error)
      ? '无法解析目录授权结果，请手动输入 NAS 绝对路径。'
      : error.message }
  }
}
