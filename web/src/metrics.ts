/**
 * 运行监控指标。
 *
 * 后端 /status 的 metrics 字段给出引擎进程的 PID、已运行秒数、累计 CPU 时钟滴答与常驻内存；
 * CPU 占用由前端按两次采样之间的滴答差与墙钟差计算，后端不需要保存采样状态。
 */

export interface RuntimeMetrics {
  pid: number
  /** 进程已运行秒数。 */
  uptime_s: number
  /** utime + stime 累计时钟滴答。 */
  cpu_ticks: number
  /** 常驻内存 KB。 */
  mem_kb: number
  /** 每秒时钟滴答数（USER_HZ）。 */
  clk_tck: number
}

export interface MetricSample {
  metrics: RuntimeMetrics
  /** 采样时刻（Date.now()）。 */
  at: number
}

function finiteNumber(value: unknown): number | null {
  // 只接受真正的数字：Number(null)、Number('') 与 Number([]) 都会变成 0，不能当成合法指标。
  return typeof value === 'number' && Number.isFinite(value) ? value : null
}

/** 解析后端指标；字段缺失或非法时返回 null，页面退回"不显示监控"。 */
export function parseRuntimeMetrics(value: unknown): RuntimeMetrics | null {
  if (!value || typeof value !== 'object') return null
  const raw = value as Record<string, unknown>
  const pid = finiteNumber(raw.pid)
  const uptime = finiteNumber(raw.uptime_s)
  const ticks = finiteNumber(raw.cpu_ticks)
  const memory = finiteNumber(raw.mem_kb)
  const tickRate = finiteNumber(raw.clk_tck ?? 100)
  if (pid === null || !Number.isInteger(pid) || pid <= 0) return null
  if (uptime === null || uptime < 0) return null
  if (ticks === null || ticks < 0) return null
  if (memory === null || memory < 0) return null
  if (tickRate === null || tickRate <= 0) return null
  return {
    pid,
    uptime_s: Math.floor(uptime),
    cpu_ticks: ticks,
    mem_kb: Math.floor(memory),
    clk_tck: tickRate,
  }
}

/** 两次采样之间的 CPU 占用百分比；样本不足、进程已换或滴答回退时返回 null。 */
export function cpuPercent(previous: MetricSample | null, current: MetricSample): number | null {
  if (!previous || previous.metrics.pid !== current.metrics.pid) return null
  const elapsed = (current.at - previous.at) / 1000
  if (elapsed < 0.5) return null
  const ticks = current.metrics.cpu_ticks - previous.metrics.cpu_ticks
  if (ticks < 0) return null
  return (ticks / current.metrics.clk_tck) / elapsed * 100
}

export function formatPercent(value: number | null): string {
  return value === null ? '—' : `${value.toFixed(1)}%`
}

export function formatMemory(kilobytes: number): string {
  if (kilobytes < 1024) return `${Math.round(kilobytes)} KB`
  if (kilobytes < 1024 * 1024) return `${(kilobytes / 1024).toFixed(1)} MB`
  return `${(kilobytes / 1024 / 1024).toFixed(2)} GB`
}

/** 运行时长按 HH:MM:SS 输出，小时数可以超过 24。 */
export function formatUptime(seconds: number): string {
  const total = Math.max(0, Math.floor(seconds))
  const hours = Math.floor(total / 3600)
  const minutes = Math.floor((total % 3600) / 60)
  const rest = total % 60
  const pad = (value: number): string => String(value).padStart(2, '0')
  return `${pad(hours)}:${pad(minutes)}:${pad(rest)}`
}
