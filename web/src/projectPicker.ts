const stateKey = 'kimicode.project-authorization'
const draftKey = 'kimicode.project-path-draft'
const base = import.meta.env.BASE_URL
const maxDraftLength = 4096

type Method = 'pickSharedFile' | 'authorizeSharedFile'

export interface ProjectAuthorizationResult {
  paths: string[]
  error: string
  renewPath?: string
  cancelled?: boolean
  draft: string
}

export function readProjectDraft(): string {
  try {
    const value = sessionStorage.getItem(draftKey)
    return typeof value === 'string' && value.length <= maxDraftLength ? value : ''
  } catch {
    return ''
  }
}

export function saveProjectDraft(value: string): void {
  try {
    if (value) sessionStorage.setItem(draftKey, value.slice(0, maxDraftLength))
    else sessionStorage.removeItem(draftKey)
  } catch {
    // 存储不可用时只失去跨页恢复能力，不影响当前输入与提交前校验。
  }
}

export function clearProjectDraft(): void {
  try {
    sessionStorage.removeItem(draftKey)
  } catch {
    // 清理失败不阻断页面操作。
  }
}

export function authorizeProject(path?: string, draft?: string): void {
  // 直接用飞牛共享目录授权路由，脱离宿主 SDK 也可用；state 先落盘再跳转，存不了就拒绝跳转。
  const draftValue = draft ?? readProjectDraft()
  const state = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
  const method: Method = path ? 'authorizeSharedFile' : 'pickSharedFile'
  const url = new URL(path ? '/app-auth/authorize-shared-file' : '/app-auth/pick-shared-file', location.origin)
  url.searchParams.set('appName', 'kimicode')
  url.searchParams.set('redirectUri', new URL(`${base}index.html`, location.origin).href)
  url.searchParams.set('state', state)
  url.searchParams.set('sidebarGroup', 'myFiles,otherShare,favorites')
  if (path) url.searchParams.set('path', path)
  sessionStorage.setItem(stateKey, JSON.stringify({ state, method, path, draft: draftValue, time: Date.now() }))
  saveProjectDraft(draftValue)
  try {
    location.assign(url.href)
  } catch (error) {
    try { sessionStorage.removeItem(stateKey) } catch { /* ignore */ }
    throw error
  }
}

function isCancelledStatus(status: string, errorCode: string): boolean {
  if (['cancel', 'cancelled', 'canceled', 'abort', 'aborted'].includes(status)) return true
  return status !== 'error' && ['user_cancel', 'user_canceled', 'user_cancelled'].includes(errorCode)
}

export function readProjectAuthorization(): ProjectAuthorizationResult | null {
  const url = new URL(location.href)
  const method = url.searchParams.get('method')
  if (method !== 'pickSharedFile' && method !== 'authorizeSharedFile') return null

  const params = new URLSearchParams(url.search)
  for (const name of ['method', 'state', 'status', 'appName', 'error', 'path']) url.searchParams.delete(name)
  try {
    history.replaceState(history.state, '', url)
  } catch {
    // 地址栏清理失败不阻断处理，一次性 state 仍会消费。
  }
  const fallbackDraft = readProjectDraft()
  try {
    const raw = sessionStorage.getItem(stateKey)
    sessionStorage.removeItem(stateKey)
    const pending = raw ? JSON.parse(raw) : null
    const draft = typeof pending?.draft === 'string' ? pending.draft : fallbackDraft
    if (!pending || typeof pending !== 'object' || !Number.isFinite(pending.time)
      || Date.now() - pending.time > 10 * 60_000 || Date.now() - pending.time < -60_000
      || typeof pending.state !== 'string' || !pending.state || pending.state !== params.get('state')
      || pending.method !== method || params.get('appName') !== 'kimicode') {
      return { paths: [], draft, error: '无法校验飞牛目录授权结果，请重新选择目录或手动输入路径。' }
    }
    const status = (params.get('status') || '').trim().toLowerCase()
    const errorCode = (params.get('error') || '').trim().toLowerCase()
    if (isCancelledStatus(status, errorCode)) {
      return { paths: [], error: '', cancelled: true, draft }
    }
    if (status !== 'success') {
      return {
        paths: [],
        draft,
        error: errorCode === 'access_denied'
          ? '目录授权被拒绝，请确认飞牛管理员身份与应用目录访问权限。'
          : '目录授权未完成，请重新选择目录或手动输入路径。',
      }
    }
    const rawPath = params.get('path')
    if (method === 'authorizeSharedFile') {
      const path = pending.path
      const returned: unknown = rawPath && rawPath !== path ? JSON.parse(rawPath) : path
      if (typeof path !== 'string' || !path.startsWith('/') || (returned !== path
        && !(Array.isArray(returned) && returned.length === 1 && returned[0] === path))) {
        return { paths: [], draft, error: '飞牛返回的目录与原工作区不一致，未更新授权。' }
      }
      return { paths: [], error: '', renewPath: path, draft }
    }
    let result: unknown
    try {
      result = JSON.parse(rawPath || '[]')
    } catch (parseError) {
      if (rawPath && rawPath.startsWith('/')) result = [rawPath]
      else throw parseError
    }
    const paths = Array.from(new Set(Array.isArray(result) ? result.filter((item): item is string =>
      typeof item === 'string' && item.startsWith('/') && !item.includes('\0')) : []))
    if (!paths.length) return { paths: [], draft, error: '未获取到有效目录路径，请手动输入 NAS 绝对路径。' }
    return { paths, error: '', draft }
  } catch (error) {
    return { paths: [], draft: fallbackDraft, error: error instanceof SyntaxError
      ? '无法解析目录授权结果，请手动输入 NAS 绝对路径。'
      : '无法读取目录授权结果，请重新选择目录或手动输入路径。' }
  }
}
