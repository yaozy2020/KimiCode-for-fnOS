import { parseServiceHealth, type ServiceHealth } from './health'
import { parseRuntimeMetrics, type RuntimeMetrics } from './metrics'

const API = `${import.meta.env.BASE_URL}api`
export const WORKSPACE_URL = `${import.meta.env.BASE_URL}web/`

export type { HealthLevel, ServiceHealth } from './health'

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
  projects: Project[]
  kimi_version: string
  engine_installed: boolean
  error: string | null
  native_web: boolean
  web_source: 'npm' | 'native' | 'compatibility' | null
  workspace_available: boolean
  workspace_message: string | null
  setup_completed?: boolean
  startup: 'follow' | 'manual'
  health?: ServiceHealth
  error_detail?: string | null
  /** 引擎进程运行指标；后端未提供时为 null。 */
  metrics?: RuntimeMetrics | null
}

export interface WebAccess {
  enabled: boolean
  port: number
  listening_port: number | null
  auth_enabled: boolean
  password_configured: boolean
  error: string | null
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

export type DiscoverErrorCategory =
  | 'auth'
  | 'validation'
  | 'unsupported'
  | 'not_found'
  | 'timeout'
  | 'network'
  | 'upstream'
  | 'format'
  | 'unknown'

export interface DiscoverErrorInfo {
  category: DiscoverErrorCategory
  label: string
  message: string
}

export class ApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
    readonly code?: string,
    readonly category?: DiscoverErrorCategory,
  ) {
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

interface RequestOptions {
  timeoutMs?: number
  sanitizeError?: boolean
}

const DISCOVER_CATEGORY_LABELS: Record<DiscoverErrorCategory, string> = {
  auth: '密钥或鉴权失败',
  validation: '连接参数有误',
  unsupported: '协议暂不支持',
  not_found: '拉取接口不可用',
  timeout: '请求超时',
  network: '网络连接失败',
  upstream: '上游服务异常',
  format: '返回格式无效',
  unknown: '拉取模型失败',
}

function classifyDiscoverPayload(status: number, data: unknown): DiscoverErrorInfo & { code?: string } {
  const result = object(data)
  const code = text(result.code) || (typeof result.code === 'number' ? String(result.code) : '')
    || text(result.error_code) || text(result.category)
  const hint = [
    code,
    text(result.category),
    text(result.error),
    text(result.message),
    text(result.msg),
    text(result.detail),
  ].join(' ').toLowerCase()

  const info = (category: DiscoverErrorCategory, label: string, message: string) => ({
    category,
    label,
    message,
    ...(code ? { code } : {}),
  })

  if (/飞牛|身份头|管理员|请求来源|登录状态/.test(hint)) {
    return info('auth', '权限或会话校验失败', '飞牛登录状态或管理员权限校验未通过，请从飞牛桌面重新打开应用后再试；您仍可在下方手动填写模型。')
  }
  if (status === 408 || status === 504 || code === 'timeout' || /timeout|timed out|超时/.test(hint)) {
    return info('timeout', DISCOVER_CATEGORY_LABELS.timeout, '连接供应商模型接口超时，请检查网络连通性或地址是否正确后重试；您仍可在下方手动填写模型。')
  }
  if (/base_url|base url|地址/.test(hint) && /重新输入/.test(hint) && /api_key|api key|密钥/.test(hint)) {
    return info('validation', '供应商连接已变化', '供应商协议或 Base URL 已变化，请重新输入 API Key 后再获取模型；您仍可在下方手动填写模型。')
  }
  if (
    status === 401 || status === 403
    || ['auth', 'unauthorized', 'forbidden', 'invalid_api_key', 'missing_api_key'].includes(code.toLowerCase())
    || /api_key|api key|密钥|鉴权|认证|unauthorized|forbidden|invalid_key/.test(hint)
  ) {
    return info('auth', DISCOVER_CATEGORY_LABELS.auth, 'API Key 无效、已过期或未提供（编辑留空时请确认已保存密钥），请核对后重试；您仍可在下方手动填写模型。')
  }
  if (status === 501 || code.toLowerCase() === 'unsupported' || /vertexai|不支持|unsupported|not_implemented/.test(hint)) {
    return info('unsupported', DISCOVER_CATEGORY_LABELS.unsupported, '当前协议类型或目标接口暂不支持自动拉取模型，请在下方手动填写模型。')
  }
  if (
    status === 400 || status === 422
    || ['validation', 'invalid_argument', 'bad_request', 'invalid_url', 'invalid_provider'].includes(code.toLowerCase())
  ) {
    if (/base_url|base url|\burl\b|地址/.test(hint)) {
      return info('validation', '连接地址有误', 'Base URL 格式无效或未填写，请检查地址后重试；您仍可在下方手动填写模型。')
    }
    if (/provider|供应商/.test(hint)) {
      return info('validation', '供应商配置有误', '供应商标识或配置无效，请检查后重试；您仍可在下方手动填写模型。')
    }
    return info('validation', DISCOVER_CATEGORY_LABELS.validation, '连接参数校验未通过，请检查协议类型、Base URL 与密钥配置后重试；您仍可在下方手动填写模型。')
  }
  if (status === 404 || status === 405) {
    return info('not_found', DISCOVER_CATEGORY_LABELS.not_found, '未找到可用的模型发现接口，请检查 Base URL 或确认管理服务已更新；您仍可在下方手动填写模型。')
  }
  if (status === 503 && /引擎|尚未启用 kimi code/.test(hint)) {
    return info('upstream', '服务版本未就绪', '请先在“服务版本”安装并启用 Kimi Code，再试一次；或先在下方手动填写模型。')
  }
  if (status === 503 && /未运行|工作区|停止/.test(hint)) {
    return info('upstream', '服务尚未就绪', '管理接口或工作区尚未就绪，请稍后重试；或先在下方手动填写模型。')
  }
  if (status === 502 || status === 503 || status >= 500) {
    return info('upstream', DISCOVER_CATEGORY_LABELS.upstream, '供应商接口返回异常或上游服务暂不可用，请稍后重试；您仍可在下方手动填写模型。')
  }
  if (status === 0) {
    return info('network', DISCOVER_CATEGORY_LABELS.network, '无法连接管理服务或目标接口，请检查网络运行状态后重试；您仍可在下方手动填写模型。')
  }
  return info('unknown', DISCOVER_CATEGORY_LABELS.unknown, '自动拉取模型未成功，请检查连接配置后重试；您仍可在下方手动填写模型。')
}

export function classifyDiscoverError(error: unknown): DiscoverErrorInfo {
  if (error instanceof ApiError) {
    if (error.category) {
      return {
        category: error.category,
        label: DISCOVER_CATEGORY_LABELS[error.category],
        message: error.message,
      }
    }
    const classified = classifyDiscoverPayload(error.status, error.code ? { code: error.code } : null)
    return {
      category: classified.category,
      label: classified.label,
      message: classified.message,
    }
  }
  return {
    category: 'unknown',
    label: DISCOVER_CATEGORY_LABELS.unknown,
    message: '自动拉取模型未成功，请检查连接配置后重试；您仍可在下方手动填写模型。',
  }
}

// 写操作需要跨站防护令牌：同源领取，绑定当前管理员账号，短期有效。
let csrf: { token: string; expiresAt: number } | null = null

const READ_METHODS = ['GET', 'HEAD', 'OPTIONS']

export async function csrfToken(): Promise<string> {
  const now = Date.now()
  if (csrf && csrf.expiresAt > now + 30_000) return csrf.token
  const response = await fetch(`${API}/csrf`, {
    mode: 'same-origin',
    credentials: 'same-origin',
    cache: 'no-store',
    headers: { Accept: 'application/json' },
    signal: AbortSignal.timeout(15_000),
  })
  if (!response.ok) {
    throw new ApiError(response.status, '无法领取访问令牌，请从飞牛桌面重新打开应用后重试。')
  }
  const data = object(await response.json())
  const token = text(data.token)
  if (!token) throw new ApiError(response.status, '管理服务未返回访问令牌，请从飞牛桌面重新打开应用后重试。')
  csrf = { token, expiresAt: now + (Number(data.expires_in) || 0) * 1000 }
  return token
}

// 所有管理写请求都走这里：补令牌，并在令牌失效（403）时重取一次再试。
export async function authorizedFetch(url: string, init: RequestInit = {}): Promise<Response> {
  const verb = (init.method ?? 'GET').toUpperCase()
  const write = !READ_METHODS.includes(verb)
  const send = async (): Promise<Response> => {
    const headers = new Headers(init.headers ?? {})
    if (write) headers.set('X-Kimicode-CSRF', await csrfToken())
    return fetch(url, { ...init, headers })
  }
  let response = await send()
  if (write && response.status === 403) {
    csrf = null
    response = await send()
  }
  return response
}

async function request(
  path: string,
  body?: object,
  method?: 'GET' | 'POST' | 'PUT' | 'DELETE',
  options?: RequestOptions,
): Promise<{ body: unknown; headers: Headers }> {
  const signal = AbortSignal.timeout(options?.timeoutMs ?? 15_000)
  const verb = method ?? (body === undefined ? 'GET' : 'POST')
  const payload = body === undefined ? undefined : JSON.stringify(body)
  let response: Response
  let raw: string
  try {
    response = await authorizedFetch(`${API}${path}`, {
      method: verb,
      mode: 'same-origin',
      credentials: 'same-origin',
      cache: 'no-store',
      headers: body === undefined
        ? { Accept: 'application/json, text/plain' }
        : { Accept: 'application/json', 'Content-Type': 'application/json' },
      body: payload,
      signal,
    })
    raw = await response.text()
  } catch {
    if (options?.sanitizeError) {
      const category: DiscoverErrorCategory = signal.aborted ? 'timeout' : 'network'
      const info = classifyDiscoverPayload(0, { code: category })
      throw new ApiError(0, info.message, category, category)
    }
    throw new ApiError(0, signal.aborted
      ? '管理服务响应超时，请刷新状态确认上次操作结果后再试。'
      : '无法连接管理服务，请检查 NAS 网络与运行状态，或从飞牛桌面重新打开应用。')
  }

  let data: unknown = null
  if (raw && response.headers.get('content-type')?.includes('json')) {
    try { data = JSON.parse(raw) } catch { /* Invalid bodies are handled below. */ }
  } else if (!options?.sanitizeError && response.headers.get('content-type')?.includes('text/plain')) {
    data = raw
  }

  if (!response.ok) {
    if (options?.sanitizeError) {
      const info = classifyDiscoverPayload(response.status, data)
      throw new ApiError(response.status, info.message, info.code, info.category)
    }
    const result = object(data)
    const nativeDetails = Array.isArray(result.details)
      ? result.details.slice(0, 2).map(item => {
          const detail = object(item)
          return `${text(detail.path)} ${text(detail.message)}`.trim()
        }).filter(Boolean).join('；')
      : ''
    const nativeMessage = text(result.msg)
    const detail = [text(result.message) || text(result.error) || text(result.detail) || nativeMessage || text(data), nativeDetails].filter(Boolean).join('：')
    const hint = response.status === 401
      ? '登录状态已失效，请重新登录飞牛并从桌面打开应用。'
      : response.status === 403
        ? '无权访问此页面，请确认飞牛管理员及应用权限后从桌面重新打开。'
        : response.status === 404
          ? '未找到管理接口，请确认应用已启动并从飞牛桌面重新打开。'
          : '请刷新状态后重试，或前往“管理日志”排查原因。'
    throw new ApiError(response.status, detail ? `${detail}（HTTP ${response.status}）。${hint}` : `请求失败（HTTP ${response.status}）。${hint}`)
  }
  if (raw && data === null && raw.trim() !== 'null') {
    if (options?.sanitizeError) {
      throw new ApiError(response.status, '供应商模型接口返回了无法解析的响应内容，请改用下方手动填写模型。', 'invalid_format', 'format')
    }
    throw new ApiError(response.status, '管理服务返回了无法解析的响应内容，请从飞牛桌面重新打开应用。')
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

export async function getWebAccess(): Promise<WebAccess> {
  const { body } = await request('/web-access')
  const value = object(body)
  if (!Number.isInteger(value.port) || (value.port as number) < 1025 || (value.port as number) > 65535
    || (value.listening_port !== null && (!Number.isInteger(value.listening_port) || (value.listening_port as number) < 1 || (value.listening_port as number) > 65535))
    || typeof value.enabled !== 'boolean' || typeof value.auth_enabled !== 'boolean' || typeof value.password_configured !== 'boolean'
    || (value.error !== null && typeof value.error !== 'string')) {
    throw new Error('管理 API 返回了无效的工作台访问设置。')
  }
  return value as unknown as WebAccess
}

export async function saveWebAccess(value: { enabled: boolean; port: number; auth_enabled: boolean; password?: string }): Promise<void> {
  await request('/web-access', value)
}

export async function getStatus(): Promise<Status> {
  const { body, headers } = await request('/status')
  const { owner, current_user, authenticated, service, project, projects, kimi_version, engine_installed, error, native_web = false, web_source = null, workspace_available, workspace_message, setup_completed, startup = 'follow', health, error_detail = null, metrics = null } = object(body)
  if (startup !== 'manual' && startup !== 'follow') throw new Error('无法读取启动方式，请刷新管理页。')
  if ((owner !== null && !isAccount(owner)) || typeof authenticated !== 'boolean' || !serviceStates.includes(service)
    || (project !== null && !isProject(project)) || !Array.isArray(projects) || !projects.every(isProject) || typeof kimi_version !== 'string' || typeof engine_installed !== 'boolean' || (error !== null && typeof error !== 'string')
    || (web_source !== null && web_source !== 'npm' && web_source !== 'native' && web_source !== 'compatibility')
    || typeof native_web !== 'boolean' || typeof workspace_available !== 'boolean' || (workspace_message !== null && typeof workspace_message !== 'string')) {
    throw new Error('管理 API 返回了无效状态。请检查应用版本后刷新。')
  }
  const username = headers.get('X-Trim-Username')
  const uid = headers.get('X-Trim-Userid')
  const account = isAccount(current_user) ? current_user : uid && username ? { uid, username: decodeHeader(username) } : undefined
  return { owner, current_user: account, authenticated, service: service as ServiceState, project, projects, kimi_version, engine_installed, error, native_web, web_source, workspace_available, workspace_message, setup_completed: setup_completed === true, startup, health: parseServiceHealth(health), error_detail: typeof error_detail === 'string' ? error_detail : null, metrics: parseRuntimeMetrics(metrics) }
}

export async function setStartup(startup: Status['startup']): Promise<void> {
  await request('/service/startup', { startup })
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

export async function setProject(path: string): Promise<void> {
  await request('/project', { path })
}

export async function renewProject(path: string): Promise<void> {
  await request('/project', { path, renew_only: true })
}

export async function removeProject(path: string): Promise<void> {
  await request('/project', { path }, 'DELETE')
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

export interface Provider {
  id: string
  type: string
  base_url?: string
  default_model?: string
  has_api_key: boolean
  status?: string
  models?: string[]
}

export interface ProviderModel {
  provider: string
  model: string
  display_name?: string
  max_context_size: number
  capabilities?: string[]
  support_efforts?: string[]
  default_effort?: string
  max_output_size?: number
  adaptive_thinking?: boolean
}

export interface ProviderModelInput {
  model: string
  max_context_size: number
  display_name?: string
  capabilities?: string[]
  max_output_size?: number
  support_efforts?: string[]
  adaptive_thinking?: boolean
  default_effort?: string
}

export interface ProviderInput {
  id: string
  type: string
  api_key?: string
  base_url?: string
  default_model?: string
  models: ProviderModelInput[]
}

export interface DiscoverProviderModelsInput {
  provider_id?: string
  type: string
  base_url: string
  api_key?: string
}

export interface DiscoveredModel {
  id: string
  owned_by?: string
}

export interface DiscoverProviderModelsResult {
  items: DiscoveredModel[]
}

function envelopeData(body: unknown): unknown {
  const result = object(body)
  if (typeof result.code !== 'number' || !('data' in result)) {
    throw new Error('供应商接口返回了无法识别的内容，请刷新后重试。')
  }
  if (result.code !== 0) {
    const details = Array.isArray(result.details)
      ? result.details.slice(0, 2).map(item => {
          const detail = object(item)
          return `${text(detail.path)} ${text(detail.message)}`.trim()
        }).filter(Boolean).join('；')
      : ''
    const message = [text(result.msg) || `供应商操作失败（错误码 ${result.code}）`, details].filter(Boolean).join('：')
    throw new ApiError(200, message)
  }
  return result.data
}

function provider(value: unknown): Provider {
  const result = object(value)
  if (typeof result.id !== 'string' || typeof result.type !== 'string' || typeof result.has_api_key !== 'boolean') {
    throw new Error('供应商列表格式无效，请刷新后重试。')
  }
  return {
    id: result.id,
    type: result.type,
    has_api_key: result.has_api_key,
    ...(typeof result.base_url === 'string' ? { base_url: result.base_url } : {}),
    ...(typeof result.default_model === 'string' ? { default_model: result.default_model } : {}),
    ...(typeof result.status === 'string' ? { status: result.status } : {}),
    ...(Array.isArray(result.models) && result.models.every(item => typeof item === 'string') ? { models: result.models } : {}),
  }
}

function providerModel(value: unknown): ProviderModel {
  const result = object(value)
  if (typeof result.provider !== 'string' || typeof result.model !== 'string'
    || typeof result.max_context_size !== 'number' || !Number.isInteger(result.max_context_size)) {
    throw new Error('模型列表格式无效，请刷新后重试。')
  }
  const strings = (input: unknown): string[] | undefined => Array.isArray(input) && input.every(item => typeof item === 'string') ? input : undefined
  const capabilities = strings(result.capabilities)
  const supportEfforts = strings(result.support_efforts)
  return {
    provider: result.provider,
    model: result.model,
    max_context_size: result.max_context_size,
    ...(typeof result.display_name === 'string' ? { display_name: result.display_name } : {}),
    ...(capabilities ? { capabilities } : {}),
    ...(supportEfforts ? { support_efforts: supportEfforts } : {}),
    ...(typeof result.default_effort === 'string' ? { default_effort: result.default_effort } : {}),
    ...(typeof result.max_output_size === 'number' ? { max_output_size: result.max_output_size } : {}),
    ...(typeof result.adaptive_thinking === 'boolean' ? { adaptive_thinking: result.adaptive_thinking } : {}),
  }
}

export async function getProviders(): Promise<Provider[]> {
  const data = object(envelopeData((await request('/providers')).body))
  if (!Array.isArray(data.items)) throw new Error('供应商列表格式无效，请刷新后重试。')
  return data.items.map(provider)
}

export async function getProvider(id: string): Promise<Provider> {
  return provider(envelopeData((await request(`/providers/${encodeURIComponent(id)}`)).body))
}

export async function getProviderModels(): Promise<ProviderModel[]> {
  const data = object(envelopeData((await request('/models')).body))
  if (!Array.isArray(data.items)) throw new Error('模型列表格式无效，请刷新后重试。')
  return data.items.map(providerModel)
}

export async function createProvider(input: ProviderInput): Promise<void> {
  envelopeData((await request('/providers', input)).body)
}

export async function updateProvider(id: string, input: ProviderInput): Promise<void> {
  envelopeData((await request(`/providers/${encodeURIComponent(id)}`, input, 'PUT')).body)
}

function discoveredModel(value: unknown): DiscoveredModel {
  const result = object(value)
  const id = text(result.id).trim()
  if (!id || (result.owned_by !== undefined && result.owned_by !== null && typeof result.owned_by !== 'string')) {
    throw new ApiError(200, '供应商返回的模型列表格式无效，请改用下方手动填写模型。', 'invalid_format', 'format')
  }
  const ownedBy = text(result.owned_by).trim()
  return ownedBy ? { id, owned_by: ownedBy } : { id }
}

export async function discoverProviderModels(input: DiscoverProviderModelsInput): Promise<DiscoverProviderModelsResult> {
  const { body } = await request('/providers:discover', input, 'POST', {
    timeoutMs: 20_000,
    sanitizeError: true,
  })
  const root = object(body)
  let payload: Record<string, unknown> = root
  if ('code' in root && typeof root.code === 'number') {
    if (root.code !== 0) {
      const info = classifyDiscoverPayload(200, root)
      throw new ApiError(200, info.message, info.code, info.category)
    }
    payload = object(root.data)
  }
  if (!Array.isArray(payload.items)) {
    throw new ApiError(200, '供应商返回的模型列表格式无效，请改用下方手动填写模型。', 'invalid_format', 'format')
  }
  return {
    items: payload.items.map(discoveredModel),
  }
}

export async function deleteProvider(id: string): Promise<void> {
  await request(`/providers/${encodeURIComponent(id)}`, undefined, 'DELETE')
}
