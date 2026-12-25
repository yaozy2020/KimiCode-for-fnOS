import assert from 'node:assert/strict'
import test from 'node:test'
import { cpuPercent, formatMemory, formatPercent, formatUptime, parseRuntimeMetrics } from '../src/metrics.ts'

const metrics = (overrides = {}) => ({ pid: 421, uptime_s: 3600, cpu_ticks: 1000, mem_kb: 102400, clk_tck: 100, ...overrides })
const sample = (at, overrides = {}) => ({ metrics: metrics(overrides), at })

test('metrics: 解析合法指标，缺字段或非法值返回 null', () => {
  assert.deepEqual(parseRuntimeMetrics(metrics()), metrics())
  assert.deepEqual(parseRuntimeMetrics({ ...metrics(), clk_tck: undefined }), metrics())
  assert.equal(parseRuntimeMetrics(null), null)
  assert.equal(parseRuntimeMetrics('metrics'), null)
  assert.equal(parseRuntimeMetrics({ ...metrics(), pid: 0 }), null)
  assert.equal(parseRuntimeMetrics({ ...metrics(), pid: 1.5 }), null)
  assert.equal(parseRuntimeMetrics({ ...metrics(), uptime_s: -1 }), null)
  assert.equal(parseRuntimeMetrics({ ...metrics(), cpu_ticks: 'many' }), null)
  assert.equal(parseRuntimeMetrics({ ...metrics(), mem_kb: null }), null)
  assert.equal(parseRuntimeMetrics({ ...metrics(), clk_tck: 0 }), null)
})

test('metrics: 两次采样按滴答差与墙钟差算 CPU 占用', () => {
  const previous = sample(0, { cpu_ticks: 1000 })
  const current = sample(7000, { cpu_ticks: 1070 })
  // 70 滴答 / 100 滴答每秒 = 0.7 秒 CPU，7 秒墙钟 → 10%
  assert.equal(cpuPercent(previous, current), 10)
  assert.equal(cpuPercent(sample(0, { cpu_ticks: 1000, clk_tck: 200 }), sample(2000, { cpu_ticks: 1100, clk_tck: 200 })), 25)
})

test('metrics: 样本不足、进程已换或滴答回退时不给占用', () => {
  assert.equal(cpuPercent(null, sample(1000)), null)
  assert.equal(cpuPercent(sample(0), sample(200)), null, '间隔不足半秒')
  assert.equal(cpuPercent(sample(0), sample(5000, { pid: 999 })), null, '进程已换')
  assert.equal(cpuPercent(sample(0, { cpu_ticks: 1000 }), sample(5000, { cpu_ticks: 900 })), null, '滴答回退')
})

test('metrics: 内存、时长与百分比按人读格式输出', () => {
  assert.equal(formatMemory(512), '512 KB')
  assert.equal(formatMemory(102400), '100.0 MB')
  assert.equal(formatMemory(1024 * 1024 * 3), '3.00 GB')
  assert.equal(formatUptime(0), '00:00:00')
  assert.equal(formatUptime(3661), '01:01:01')
  assert.equal(formatUptime(3600 * 27 + 754), '27:12:34')
  assert.equal(formatUptime(-5), '00:00:00')
  assert.equal(formatPercent(null), '—')
  assert.equal(formatPercent(1.5), '1.5%')
})
