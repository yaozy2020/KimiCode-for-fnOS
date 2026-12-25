import type { MessageKey } from './i18n'

export type HealthLevel = 'ok' | 'slow' | 'unresponsive' | 'stalled'

export interface ServiceHealth {
  level: HealthLevel
  transient_failed: boolean
  failures: number
  duration_seconds: number
  reason: string | null
  http_status: number | null
  target: string | null
  stage: string | null
  probe_ms: number
}

const HEALTH_LEVELS: readonly HealthLevel[] = ['ok', 'slow', 'unresponsive', 'stalled']

const REASON_MESSAGE_KEYS: Record<string, MessageKey> = {
  connect_failed: 'health.reason.connect_failed',
  connect_timeout: 'health.reason.connect_timeout',
  probe_timeout: 'health.reason.probe_timeout',
  request_timeout: 'health.reason.request_timeout',
  handshake_failed: 'health.reason.handshake_failed',
  connect_refused: 'health.reason.connect_refused',
  listener_missing: 'health.reason.listener_missing',
  request_failed: 'health.reason.request_failed',
  http_status: 'health.reason.http_status',
  body_read_failed: 'health.reason.body_read_failed',
  body_parse_failed: 'health.reason.body_parse_failed',
  healthz_not_ok: 'health.reason.healthz_not_ok',
  meta_invalid: 'health.reason.meta_invalid',
  version_missing: 'health.reason.version_missing',
}

const PROBE_TARGETS: readonly string[] = ['healthz', 'meta']
const PROBE_STAGES: readonly string[] = ['connect', 'handshake', 'response', 'body', 'parse', 'validate']

const STAGE_MESSAGE_KEYS: Record<string, MessageKey> = {
  connect: 'health.stage.connect',
  handshake: 'health.stage.handshake',
  response: 'health.stage.response',
  body: 'health.stage.body',
  parse: 'health.stage.parse',
  validate: 'health.stage.validate',
}

export function defaultServiceHealth(): ServiceHealth {
  return {
    level: 'ok',
    transient_failed: false,
    failures: 0,
    duration_seconds: 0,
    reason: null,
    http_status: null,
    target: null,
    stage: null,
    probe_ms: 0,
  }
}

function nonNegativeInteger(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? Math.floor(value) : 0
}

export function parseServiceHealth(value: unknown): ServiceHealth {
  const raw = value !== null && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : {}
  const level = HEALTH_LEVELS.includes(raw.level as HealthLevel) ? raw.level as HealthLevel : 'ok'
  return {
    level,
    transient_failed: typeof raw.transient_failed === 'boolean' ? raw.transient_failed : level !== 'ok',
    failures: nonNegativeInteger(raw.failures),
    duration_seconds: nonNegativeInteger(raw.duration_seconds),
    reason: typeof raw.reason === 'string' && raw.reason.trim() ? raw.reason.trim() : null,
    http_status: typeof raw.http_status === 'number' && Number.isInteger(raw.http_status)
      && raw.http_status >= 100 && raw.http_status <= 599 ? raw.http_status : null,
    target: typeof raw.target === 'string' && PROBE_TARGETS.includes(raw.target) ? raw.target : null,
    stage: typeof raw.stage === 'string' && PROBE_STAGES.includes(raw.stage) ? raw.stage : null,
    probe_ms: nonNegativeInteger(raw.probe_ms),
  }
}

export function healthHasIssue(health: ServiceHealth): boolean {
  return health.transient_failed || health.level !== 'ok'
}

export function healthTitleKey(health: ServiceHealth): MessageKey {
  if (health.level === 'ok') return health.transient_failed ? 'health.level.transient' : 'health.level.ok'
  return `health.level.${health.level}`
}

export function healthAdviceKey(health: ServiceHealth): MessageKey | null {
  if (health.level === 'ok') return health.transient_failed ? 'health.advice.transient' : null
  if (health.level === 'slow') return 'health.advice.slow'
  if (health.level === 'unresponsive') return 'health.advice.unresponsive'
  return 'health.advice.stalled'
}

export function healthReasonKey(reason: string | null): MessageKey | null {
  return reason ? REASON_MESSAGE_KEYS[reason] ?? null : null
}

export function healthStageKey(stage: string | null): MessageKey | null {
  return stage ? STAGE_MESSAGE_KEYS[stage] ?? null : null
}

export function formatHealthDuration(seconds: number): { minutes: number; seconds: number } {
  const total = nonNegativeInteger(seconds)
  return { minutes: Math.floor(total / 60), seconds: total % 60 }
}
