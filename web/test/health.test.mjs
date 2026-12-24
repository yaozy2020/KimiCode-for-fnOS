import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createServer } from 'vite'
import {
  defaultServiceHealth, formatHealthDuration, healthAdviceKey, healthHasIssue,
  healthReasonKey, healthStageKey, healthTitleKey, parseServiceHealth,
} from '../src/health.ts'
import { getSetupStep } from '../src/setup.ts'
import { zhCN } from '../src/locales/zh-CN.ts'
import { en } from '../src/locales/en.ts'

function statusPayload(overrides = {}) {
  return {
    owner: null,
    current_user: { uid: 1000, username: 'admin' },
    authenticated: true,
    service: 'running',
    project: { path: '/vol1/a', writable: true, authorized: true },
    projects: [{ path: '/vol1/a', writable: true, authorized: true }],
    kimi_version: '2.10.1',
    engine_installed: true,
    error: null,
    native_web: false,
    web_source: 'npm',
    workspace_available: true,
    workspace_message: null,
    setup_completed: true,
    startup: 'follow',
    ...overrides,
  }
}

test('缺失或非法 health 整体回退为正常默认值', () => {
  for (const value of [undefined, null, '', 0, [], 'slow']) {
    assert.deepEqual(parseServiceHealth(value), defaultServiceHealth())
  }
  assert.deepEqual(parseServiceHealth({}), defaultServiceHealth())
})

test('health 部分字段缺失时按等级补齐瞬时失败标记并保留合法值', () => {
  assert.deepEqual(parseServiceHealth({ level: 'slow' }), {
    level: 'slow', transient_failed: true, failures: 0, duration_seconds: 0, reason: null, http_status: null, target: null, stage: null, probe_ms: 0,
  })
  assert.deepEqual(parseServiceHealth({ level: 'stalled', transient_failed: true, failures: 37, duration_seconds: 195.8, reason: ' probe_timeout ', http_status: 503 }), {
    level: 'stalled', transient_failed: true, failures: 37, duration_seconds: 195, reason: 'probe_timeout', http_status: 503, target: null, stage: null, probe_ms: 0,
  })
})

test('health 非法子字段逐项清洗而不是抛错', () => {
  const parsed = parseServiceHealth({
    level: 'broken', transient_failed: 'yes', failures: -3, duration_seconds: Number.POSITIVE_INFINITY,
    reason: '   ', http_status: 700,
  })
  assert.deepEqual(parsed, defaultServiceHealth())
  assert.equal(parseServiceHealth({ http_status: 99 }).http_status, null)
  assert.equal(parseServiceHealth({ http_status: 200.5 }).http_status, null)
  assert.equal(parseServiceHealth({ http_status: '503' }).http_status, null)
  assert.equal(parseServiceHealth({ failures: Number.NaN }).failures, 0)
  assert.equal(parseServiceHealth({ level: 'unresponsive', transient_failed: false }).transient_failed, false)
})

test('四级与单次失败的标题、建议和数据状态独立映射', () => {
  const clean = parseServiceHealth({ level: 'ok', transient_failed: false })
  assert.equal(healthHasIssue(clean), false)
  assert.equal(healthTitleKey(clean), 'health.level.ok')
  assert.equal(healthAdviceKey(clean), null)

  const transient = parseServiceHealth({ level: 'ok', transient_failed: true, failures: 1, duration_seconds: 4 })
  assert.equal(healthHasIssue(transient), true)
  assert.equal(healthTitleKey(transient), 'health.level.transient')
  assert.equal(healthAdviceKey(transient), 'health.advice.transient')

  for (const [level, seconds] of [['slow', 15], ['unresponsive', 60], ['stalled', 180]]) {
    const health = parseServiceHealth({ level, transient_failed: true, failures: 10, duration_seconds: seconds })
    assert.equal(health.level, level)
    assert.equal(healthHasIssue(health), true)
    assert.equal(healthTitleKey(health), `health.level.${level}`)
    assert.ok(healthAdviceKey(health)?.startsWith('health.advice.'))
  }
})

test('持续时长格式化兼容分秒与异常数值', () => {
  assert.deepEqual(formatHealthDuration(0), { minutes: 0, seconds: 0 })
  assert.deepEqual(formatHealthDuration(59.9), { minutes: 0, seconds: 59 })
  assert.deepEqual(formatHealthDuration(65), { minutes: 1, seconds: 5 })
  assert.deepEqual(formatHealthDuration(195), { minutes: 3, seconds: 15 })
  assert.deepEqual(formatHealthDuration(-1), { minutes: 0, seconds: 0 })
  assert.deepEqual(formatHealthDuration(Number.NaN), { minutes: 0, seconds: 0 })
})

test('所有健康文案键在中文与英文词典同步存在，原因码可映射', () => {
  const zhKeys = Object.keys(zhCN).filter(key => key.startsWith('health.')).sort()
  const enKeys = Object.keys(en).filter(key => key.startsWith('health.')).sort()
  assert.deepEqual(enKeys, zhKeys)
  assert.ok(zhKeys.length > 20)
  for (const key of zhKeys) {
    assert.ok(zhCN[key].length > 0, key)
    assert.ok(en[key].length > 0, key)
  }
  for (const code of ['connect_failed', 'connect_timeout', 'connect_refused', 'listener_missing', 'probe_timeout', 'request_timeout', 'request_failed', 'handshake_failed', 'http_status', 'body_read_failed', 'body_parse_failed', 'healthz_not_ok', 'meta_invalid', 'version_missing']) {
    const key = healthReasonKey(code)
    assert.ok(key && key in zhCN, code)
  }
  assert.equal(healthReasonKey(null), null)
  assert.equal(healthReasonKey('unknown_code'), null)
  assert.equal(healthStageKey('connect'), 'health.stage.connect')
  assert.equal(healthStageKey('http_response'), null)
  assert.equal(healthStageKey(null), null)
})

test('target/stage/probe_ms 字段按白名单与非负整数清洗', () => {
  const full = parseServiceHealth({
    level: 'slow', transient_failed: true, reason: 'request_timeout', target: 'meta', stage: 'response', probe_ms: 3001.9,
  })
  assert.equal(full.target, 'meta')
  assert.equal(full.stage, 'response')
  assert.equal(full.probe_ms, 3001)
  const bad = parseServiceHealth({ target: 'http://evil', stage: 'unknown', probe_ms: -4 })
  assert.equal(bad.target, null)
  assert.equal(bad.stage, null)
  assert.equal(bad.probe_ms, 0)
})

test('getStatus 兼容缺失、部分或异常 health，且不改变 service 与工作台可用性', async (t) => {
  const webRoot = fileURLToPath(new URL('..', import.meta.url))
  const vite = await createServer({
    configFile: false,
    root: webRoot,
    base: '/app/kimicode/',
    logLevel: 'silent',
    appType: 'custom',
    server: { middlewareMode: true, hmr: false, watch: null },
  })
  t.after(() => vite.close())
  const { getStatus } = await vite.ssrLoadModule('/src/api.ts')

  const originalFetch = globalThis.fetch
  t.after(() => { globalThis.fetch = originalFetch })
  let payload = statusPayload()
  globalThis.fetch = async () => new Response(JSON.stringify(payload), {
    status: 200,
    headers: { 'content-type': 'application/json' },
  })

  const legacy = await getStatus()
  assert.deepEqual(legacy.health, defaultServiceHealth())
  assert.equal(legacy.service, 'running')
  assert.equal(legacy.workspace_available, true)
  assert.equal(getSetupStep(legacy), null)

  for (const health of [
    { level: 'slow', failures: 4, duration_seconds: 18, reason: 'request_timeout', http_status: null },
    { level: 'stalled', transient_failed: true, failures: 40, duration_seconds: 200, reason: 'probe_timeout', http_status: null },
    { level: 'unknown', failures: 'bad' },
    'invalid',
    null,
  ]) {
    payload = statusPayload({ health, error_detail: '信号 SIGKILL（编号 9）' })
    const status = await getStatus()
    assert.equal(status.error_detail, '信号 SIGKILL（编号 9）')
    assert.equal(status.service, 'running')
    assert.equal(status.workspace_available, true)
    assert.equal(status.error, null)
    assert.ok(status.health.level === 'ok' || ['slow', 'stalled'].includes(status.health.level))
    assert.equal(getSetupStep(status), null)
  }

  payload = statusPayload({ service: 'not-a-service', health: { level: 'stalled' } })
  await assert.rejects(() => getStatus(), /无效状态/)
})
