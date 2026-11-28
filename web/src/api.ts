const API = `${import.meta.env.BASE_URL}api`
export const WORKSPACE_URL = `${import.meta.env.BASE_URL}web/`

export type ServiceState = 'stopped' | 'starting' | 'running' | 'stopping' | 'error'

export interface Account {
  uid: string | number
  username: string
}

export interface Project {
  path: string
  writable: boolean
  authorized: boolean
}

export interface Status {
  owner: Account | null
  current_user?: Account
  authenticated: boolean
  service: ServiceState
  project: Project | null
  kimi_version: string
  error: string | null
  workspace_available: boolean
  workspace_message: string | null
}

export interface DeviceCode {
  url: string
  userCode: string
  expiresAt: number | null
  pollMs: number
}

export interface DeviceStatus {
  state: 'idle' | 'pending' | 'expired' | 'authenticated' | 'error'
  code: DeviceCode | null
  error: string
}

export class ApiError extends Error {
  constructor(readonly status: number, message: string) {
    super(message)
    this.name = 'ApiError'
  }
}

function object(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' ? value as Record<string, unknown> : {}
}

function text(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : '请稍后重试。'
}

async function request(path: string, body?: object): Promise<{ body: unknown; headers: Headers }> {
  const signal = AbortSignal.timeout(15_000)
  let response: Response
  let raw: string
  try {
    response = await fetch(`${API}${path}`, {
      method: body === undefined ? 'GET' : 'POST',
      mode: 'same-origin',
      credentials: 'same-origin',
      cache: 'no-store',
      headers: body === undefined
        ? { Accept: 'application/json, text/plain' }
        : { Accept: 'application/json', 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal,
    })
    raw = await response.text()
  } catch {
    throw new ApiError(0, signal.aborted
      ? '管理服务响应超时。请刷新状态，确认上一次操作结果后重试。'
      : '无法连接管理服务。请从飞牛桌面重新打开应用，或检查 NAS 网络和应用状态。')
  }

  let data: unknown = null
  if (raw && response.headers.get('content-type')?.includes('json')) {
    try { data = JSON.parse(raw) } catch { /* Invalid bodies are handled below. */ }
  } else if (response.headers.get('content-type')?.includes('text/plain')) {
    data = raw
  }

  if (!response.ok) {
    const result = object(data)
    const detail = text(result.message) || text(result.error) || text(result.detail) || text(data)
    const hint = response.status === 401
      ? '请登录飞牛并从飞牛桌面重新打开应用。'
      : response.status === 403
        ? '请检查飞牛管理员、应用所有者权限，并从飞牛桌面打开应用。'
        : response.status === 404
          ? '请确认应用已启动，并从飞牛桌面打开管理页。'
          : '请刷新状态后重试，或查看管理日志。'
    throw new ApiError(response.status, detail ? `${detail}（HTTP ${response.status}）。${hint}` : `请求失败（HTTP ${response.status}）。${hint}`)
  }
  if (raw && data === null && raw.trim() !== 'null') {
    throw new ApiError(response.status, '管理 API 返回了无法识别的内容。请从飞牛桌面重新打开应用。')
  }
  return { body: data, headers: response.headers }
}

function isAccount(value: unknown): value is Account {
  const { uid, username } = object(value)
  return (typeof uid === 'string' || typeof uid === 'number') && typeof username === 'string'
}

function isProject(value: unknown): value is Project {
  const { path, writable, authorized } = object(value)
  return typeof path === 'string' && typeof writable === 'boolean' && typeof authorized === 'boolean'
}

const serviceStates: readonly unknown[] = ['stopped', 'starting', 'running', 'stopping', 'error']

export async function getStatus(): Promise<Status> {
  const { body, headers } = await request('/status')
  const { owner, current_user, authenticated, service, project, kimi_version, error, workspace_available, workspace_message } = object(body)
  if ((owner !== null && !isAccount(owner)) || typeof authenticated !== 'boolean' || !serviceStates.includes(service)
    || (project !== null && !isProject(project)) || typeof kimi_version !== 'string' || (error !== null && typeof error !== 'string')
    || typeof workspace_available !== 'boolean' || (workspace_message !== null && typeof workspace_message !== 'string')) {
    throw new Error('管理 API 返回了无效状态。请检查应用版本后刷新。')
  }
  const username = headers.get('X-Trim-Username')
  const uid = headers.get('X-Trim-Userid')
  const account = isAccount(current_user) ? current_user : uid && username ? { uid, username: decodeHeader(username) } : undefined
  return { owner, current_user: account, authenticated, service: service as ServiceState, project, kimi_version, error, workspace_available, workspace_message }
}

function decodeHeader(value: string): string {
  try {
    // Fetch exposes header bytes as Latin-1 while the gateway identity is UTF-8.
    return new TextDecoder('utf-8', { fatal: true }).decode(Uint8Array.from(value, character => character.charCodeAt(0)))
  } catch {
    return value
  }
}

function deviceStatus(data: unknown): DeviceStatus {
  const result = object(data)
  const state = result.status
  if (state === 'idle' || state === 'expired' || state === 'authenticated') return { state, code: null, error: '' }
  if (state === 'error') return { state, code: null, error: text(result.error) || '设备授权未完成。' }
  if (state === 'pending' && result.device === null) return { state, code: null, error: '' }
  if (state === 'pending') {
    const { verification_uri, user_code, expires_at, interval } = object(result.device)
    try {
      const url = new URL(text(verification_uri))
      if (url.protocol === 'https:' && !url.username && !url.password
        && typeof user_code === 'string' && user_code && typeof expires_at === 'number' && typeof interval === 'number') {
        const code = { url: url.href, userCode: user_code, expiresAt: expires_at * 1_000, pollMs: Math.max(2_000, interval * 1_000) }
        return { state, code, error: '' }
      }
    } catch { /* Fall through to the device response error. */ }
  }
  throw new Error('设备登录接口返回了无法识别的状态。请刷新状态后重试。')
}

export async function getDevice(): Promise<DeviceStatus> {
  return deviceStatus((await request('/auth/device')).body)
}

export async function startDevice(): Promise<DeviceStatus> {
  return deviceStatus((await request('/auth/device', {})).body)
}

export async function claimOwner(): Promise<void> {
  await request('/owner/claim', {})
}

export async function setProject(path: string): Promise<void> {
  await request('/project', { path })
}

export async function setService(action: 'start' | 'stop'): Promise<void> {
  await request(`/service/${action}`, {})
}

export async function getLogs(): Promise<string> {
  const { body } = await request('/logs')
  if (typeof body === 'string') return body
  const result = object(body)
  const logs = result.lines ?? result.logs ?? body
  if (typeof logs === 'string') return logs
  if (Array.isArray(logs) && logs.every(line => typeof line === 'string')) return logs.join('\n')
  throw new Error('日志格式无法读取。请检查应用版本后重试。')
}
