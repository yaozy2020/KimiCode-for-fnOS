<script setup lang="ts">
import { copyText } from 'fnos-console-ui/clipboard'
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import {
  ApiError, WORKSPACE_URL, errorMessage, getDevice, getLogs, getStatus, removeProject, renewProject, setProject, setService, setStartup, startDevice,
  type DeviceStatus, type ServiceState, type Status,
} from './api'
import SectionNav from './views/SectionNav.vue'
import SetupGuide from './views/SetupGuide.vue'
import EnginesPanel from './views/EnginesPanel.vue'
import ProvidersPanel from './views/ProvidersPanel.vue'
import WebAccessPanel from './views/WebAccessPanel.vue'
import AboutDialog from './views/AboutDialog.vue'
import ActionLink from './components/ActionLink.vue'
import KimiIcon from './views/KimiIcon.vue'
import { authorizeProject, clearProjectDraft, readProjectAuthorization, readProjectDraft, saveProjectDraft } from './projectPicker'
import { getSetupStep } from './setup'
import { formatHealthDuration, healthAdviceKey, healthHasIssue, healthReasonKey, healthStageKey, healthTitleKey, parseServiceHealth } from './health'
import { cpuPercent, formatMemory, formatPercent, formatUptime, type MetricSample } from './metrics'
import { resolveConsoleView } from './viewRouting'
import type { ConsoleRequestedView as RequestedView, ConsoleView as View } from './viewRouting'
import { t } from './i18n'

type Action = 'device' | 'project' | 'remove' | 'start' | 'stop' | 'startup'
type EngineIntent = 'check' | 'manage'
type NavSection = 'overview' | 'configuration' | 'providers' | 'authorization' | 'logs'

function viewFromHash(hash: string): RequestedView | null {
  if (hash === '#configuration') return 'engines'
  if (hash === '#providers') return 'providers'
  if (hash === '#authorization') return 'project'
  if (hash === '#logs') return 'logs'
  if (hash === '#overview') return 'overview'
  if (hash === '#device') return 'device'
  return null
}

// 带文案的表用 computed，切换语言后标签跟着更新。
const titles = computed<Record<View, string>>(() => ({
  engines: t('app.title.engines'), overview: t('app.title.overview'), device: t('app.title.device'),
  project: t('app.title.project'), providers: t('app.title.providers'), logs: t('app.title.logs'),
  waiting: t('app.title.waiting'), unavailable: t('app.title.unavailable'),
}))
const serviceLabels = computed<Record<ServiceState, string>>(() => ({
  stopped: t('service.stopped'), starting: t('service.starting'), running: t('service.running'),
  stopping: t('service.stopping'), error: t('service.error'),
}))
// 外壳版本由构建脚本从 app/manifest 注入；本地未注入时隐藏该行，不显示占位版本。
const appVersion = String(import.meta.env.VITE_APP_VERSION ?? '')
const aboutDialog = ref<InstanceType<typeof AboutDialog>>()

const status = ref<Status | null>(null)
const metricSample = ref<MetricSample | null>(null)
const cpuLoad = ref<number | null>(null)
const metricTiles = computed(() => {
  const metrics = status.value?.metrics
  if (!metrics || status.value?.service !== 'running') return []
  return [
    { key: 'cpu', label: t('overview.metrics.cpu'), value: formatPercent(cpuLoad.value) },
    { key: 'memory', label: t('overview.metrics.memory'), value: formatMemory(metrics.mem_kb) },
    { key: 'pid', label: t('overview.metrics.pid'), value: String(metrics.pid) },
    { key: 'uptime', label: t('overview.metrics.uptime'), value: formatUptime(metrics.uptime_s) },
  ]
})
const statusError = ref('')
const statusLoading = ref(false)
const action = ref<Action | null>(null)
const actionError = ref('')
const notice = ref('')
const initialHashView = viewFromHash(location.hash)
const requestedView = ref<RequestedView>(initialHashView ?? 'overview')
const navigated = ref(initialHashView !== null)
const engineIntent = ref<EngineIntent>('manage')
const heading = ref<HTMLHeadingElement>()
const serviceHeading = ref<HTMLHeadingElement>()
const dialog = ref<HTMLDialogElement>()
const removalDialog = ref<HTMLDialogElement>()
const removalPath = ref('')
const removalError = ref('')
const pathInput = ref<HTMLInputElement>()
const codeElement = ref<HTMLElement>()
const projectPath = ref('')
const confirmedPath = ref('')
const pickedPaths = ref<string[]>([])
const projectError = ref('')
const projectNotice = ref('')
const picking = ref(false)
const dialogError = ref('')
const engineLogUrl = `${import.meta.env.BASE_URL}api/logs/engine`
const engineLogStreamUrl = `${import.meta.env.BASE_URL}api/logs/stream`
interface LiveLogLine { time: string; text: string; count: number }
const liveLogs = ref<LiveLogLine[]>([])
const autoScrollLogs = ref(true)
const logListEl = ref<HTMLElement | null>(null)
let logSource: EventSource | null = null
let logGeneration = 0
const logConnection = ref<'idle' | 'connecting' | 'connected' | 'reconnecting' | 'closed'>('idle')
const logConnectionLabel = computed(() => ({
  idle: '', connecting: t('logs.connecting'), connected: t('logs.connected'),
  reconnecting: t('logs.reconnecting'), closed: t('logs.closed'),
})[logConnection.value])

function appendLogLine(raw: string) {
  for (const line of raw.split(/\r?\n/)) {
    if (!line.trim()) continue
    const timestamp = /^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}) (.*)$/.exec(line)
    const time = timestamp?.[1] ?? ''
    const text = timestamp?.[2] ?? line
    const last = liveLogs.value[liveLogs.value.length - 1]
    if (last && last.text === text) {
      last.count += 1
    } else {
      liveLogs.value.push({ time, text, count: 1 })
      if (liveLogs.value.length > 200) liveLogs.value.splice(0, liveLogs.value.length - 200)
    }
  }
  if (autoScrollLogs.value) {
    void nextTick(() => {
      if (logListEl.value) logListEl.value.scrollTop = logListEl.value.scrollHeight
    })
  }
}

function logLevel(text: string): 'error' | 'info' {
  return /失败|错误|无法|拒绝|不存在/.test(text) ? 'error' : 'info'
}

function startLogStream() {
  if (logSource || view.value !== 'logs') return
  const source = new EventSource(engineLogStreamUrl)
  logSource = source
  logConnection.value = 'connecting'
  source.onopen = () => {
    if (logSource === source) logConnection.value = 'connected'
  }
  source.onmessage = event => {
    if (logSource === source) appendLogLine(event.data)
  }
  source.onerror = () => {
    if (logSource === source) {
      logConnection.value = source.readyState === EventSource.CLOSED ? 'closed' : 'reconnecting'
    }
  }
}

function stopLogStream() {
  // 作废尚未返回的历史请求，离开后再返回时可立即发起新请求。
  logGeneration += 1
  logsLoading.value = false
  logSource?.close()
  logSource = null
  logConnection.value = 'idle'
}

onUnmounted(stopLogStream)

const logsError = ref('')
const logsLoading = ref(false)
const device = ref<DeviceStatus | null>(null)
const deviceError = ref('')
const deviceLoading = ref(false)
const now = ref(Date.now())
let statusRequest: Promise<boolean> | undefined
let deviceRequest: Promise<void> | undefined
let nextStatusCheck = 0
let nextDeviceCheck = 0
let timer: number | undefined

const setupStep = computed(() => status.value ? getSetupStep(status.value) : null)
const view = computed<View>(() => resolveConsoleView({
  hasStatus: !!status.value,
  hasStatusError: !!statusError.value,
  requestedView: requestedView.value,
  navigated: navigated.value,
  setupStep: setupStep.value,
}))
const service = computed(() => status.value?.service)
const existingWorkspace = computed(() => status.value?.projects.find(project => project.path === confirmedPath.value))
const needsRenewal = computed(() => existingWorkspace.value && (!existingWorkspace.value.authorized || !existingWorkspace.value.writable))
const serviceChanging = computed(() => service.value === 'starting' || service.value === 'stopping')
const canUseProject = computed(() => !!status.value?.projects.some(project => project.authorized && project.writable))
const allProjectsUsable = computed(() => !!status.value?.projects.length && status.value.projects.every(project => project.authorized && project.writable))
const canOpen = computed(() => !action.value && !statusError.value && status.value?.workspace_available && canUseProject.value && service.value === 'running')
const currentAdmin = computed(() => status.value?.current_user)
const deviceCode = computed(() => device.value?.code ?? null)
const expiresIn = computed(() => {
  const expiration = deviceCode.value?.expiresAt
  return expiration ? Math.max(0, Math.ceil((expiration - now.value) / 1_000)) : null
})
const expired = computed(() => device.value?.state === 'expired' || expiresIn.value === 0)
const waitingForDevice = computed(() => device.value?.state === 'pending' && !expired.value)
const expirationLabel = computed(() => {
  const seconds = expiresIn.value ?? 0
  return t('device.expires', { minutes: Math.floor(seconds / 60), seconds: String(seconds % 60).padStart(2, '0') })
})
const showSetup = computed(() => setupStep.value !== null && (view.value === 'engines' || view.value === 'project' || view.value === 'overview'))
const pageTitle = computed(() => {
  if (showSetup.value && view.value === 'engines') return t('app.title.setupEngines')
  if (showSetup.value && view.value === 'project' && !status.value?.projects.length) return t('app.title.setupProject')
  return titles.value[view.value]
})
const serviceState = computed(() => {
  if (statusError.value) return ''
  const state = status.value?.service
  return state === 'running' ? 'running' : state === 'starting' || state === 'stopping' ? 'degraded' : 'stopped'
})
const runtimeHealth = computed(() => parseServiceHealth(status.value?.health))
const runtimeHealthIssue = computed(() => healthHasIssue(runtimeHealth.value))
const runtimeHealthTitle = computed(() => t(healthTitleKey(runtimeHealth.value)))
const runtimeHealthAdvice = computed(() => {
  const key = healthAdviceKey(runtimeHealth.value)
  return key ? t(key) : ''
})
const runtimeHealthReason = computed(() => {
  const health = runtimeHealth.value
  const key = healthReasonKey(health.reason)
  const reasonText = key ? t(key) : health.reason || ''
  if (!reasonText) return ''
  const targetPath = health.target === 'healthz' ? '/api/v1/healthz' : health.target === 'meta' ? '/api/v1/meta' : ''
  const stageKey = healthStageKey(health.stage)
  const context = [
    targetPath ? t('health.targetPrefix', { target: targetPath }) : '',
    stageKey ? t(stageKey) : '',
  ].filter(Boolean).join(' · ')
  return context ? `${context}：${reasonText}` : reasonText
})
const runtimeHealthDuration = computed(() => {
  const { minutes, seconds } = formatHealthDuration(runtimeHealth.value.duration_seconds)
  return minutes > 0
    ? t('health.durationMinutes', { minutes, seconds })
    : t('health.durationSeconds', { seconds })
})

watch(pageTitle, title => { document.title = `${title} · Kimi Code` }, { immediate: true })
watch(projectPath, value => { saveProjectDraft(value) })

const pickingLabel = computed(() => t('project.picking'))
const pickingHint = computed(() => t('project.pickingHint'))
const pickCancelledText = computed(() => t('project.pickCancelled'))
const pickSelectedText = computed(() => t('project.pickSelected'))

watch(view, async (next, previous) => {
  notice.value = ''
  actionError.value = ''
  if (next === 'device') void refreshDevice()
  if (next === 'logs') void refreshLogs()
  else stopLogStream()
  if (previous === 'device') {
    device.value = null
    deviceError.value = ''
  }
  if (next === 'unavailable') {
    if (dialog.value?.open) dialog.value.close()
    if (removalDialog.value?.open) removalDialog.value.close()
  }
  if (next !== 'waiting' && previous !== undefined && previous !== 'waiting') {
    await nextTick()
    if (!dialog.value?.open) heading.value?.focus()
  }
}, { immediate: true })

function refreshStatus(): Promise<boolean> {
  if (statusRequest) return statusRequest
  statusLoading.value = true
  statusRequest = (async () => {
    try {
      const fresh = await getStatus()
      if (fresh.authenticated && requestedView.value === 'device') showSection('overview', '#overview', true)
      status.value = fresh
      const metrics = fresh.metrics ?? null
      if (metrics) {
        const next: MetricSample = { metrics, at: Date.now() }
        cpuLoad.value = cpuPercent(metricSample.value, next)
        metricSample.value = next
      } else {
        metricSample.value = null
        cpuLoad.value = null
      }
      statusError.value = ''
      return true
    } catch (error) {
      if (error instanceof ApiError && (error.status === 401 || error.status === 403)) status.value = null
      statusError.value = errorMessage(error)
      return false
    } finally {
      statusLoading.value = false
      nextStatusCheck = Date.now() + (serviceChanging.value ? 2_000 : 7_000)
      statusRequest = undefined
    }
  })()
  return statusRequest
}

function updateDevice(result: DeviceStatus): void {
  const old = deviceCode.value
  if (result.state === 'pending' && old) {
    if (!result.code) result = { ...result, code: old }
    else if (result.code.userCode === old.userCode && old.expiresAt !== null) {
      result.code.expiresAt = Math.min(result.code.expiresAt ?? old.expiresAt, old.expiresAt)
    }
  }
  device.value = result
  nextDeviceCheck = Date.now() + (result.code?.pollMs ?? 3_000)
}

function refreshDevice(): Promise<void> {
  if (deviceRequest) return deviceRequest
  deviceLoading.value = true
  deviceRequest = (async () => {
    try {
      const result = await getDevice()
      if (view.value !== 'device') return
      deviceError.value = ''
      updateDevice(result)
      if (result.state === 'authenticated') await refreshStatus()
    } catch (error) {
      if (view.value !== 'device') return
      if (error instanceof ApiError && (error.status === 401 || error.status === 403)) await refreshStatus()
      deviceError.value = errorMessage(error)
      nextDeviceCheck = Date.now() + 7_000
    } finally {
      deviceLoading.value = false
      deviceRequest = undefined
    }
  })()
  return deviceRequest
}

async function refreshLogs(): Promise<void> {
  if (logsLoading.value || view.value !== 'logs') return
  stopLogStream()
  const generation = logGeneration
  logsLoading.value = true
  logsError.value = ''
  liveLogs.value = []
  try {
    const text = await getLogs()
    if (generation !== logGeneration || view.value !== 'logs') return
    appendLogLine(text)
    startLogStream()
  } catch (error) {
    if (generation !== logGeneration || view.value !== 'logs') return
    logsError.value = errorMessage(error)
    if (error instanceof ApiError && (error.status === 401 || error.status === 403)) {
      await refreshStatus()
    }
  } finally {
    if (generation === logGeneration) logsLoading.value = false
  }
}

async function mutate(next: Action, perform: () => Promise<void>, success: string): Promise<boolean> {
  if (action.value || statusError.value) return false
  action.value = next
  actionError.value = ''
  notice.value = ''
  try {
    await statusRequest
    if (statusError.value) return false
    await perform()
    const fresh = await refreshStatus()
    if (fresh) notice.value = success
    return true
  } catch (error) {
    await refreshStatus()
    actionError.value = errorMessage(error)
    return false
  } finally {
    action.value = null
  }
}

function requestDevice(): void {
  void mutate('device', async () => {
    await deviceRequest
    deviceError.value = ''
    updateDevice(await startDevice())
  }, '')
}

async function checkLogin(): Promise<void> {
  await refreshStatus()
  if (view.value === 'device') await refreshDevice()
}

async function copyCode(): Promise<void> {
  const code = deviceCode.value?.userCode
  if (!code || expired.value) return
  // 共享层 copyText 原语（方案 1）：unsupported/failed 都继续本地 Range/execCommand 回退，
  // 不混入后置过期复查；unsupported 的 Promise 会让旧同步回退多一个微任务。
  const result = await copyText(code)
  if (result.status === 'copied') {
    notice.value = t('device.copied')
    return
  }
  const selection = getSelection()
  if (!selection || !codeElement.value) return
  const range = document.createRange()
  range.selectNodeContents(codeElement.value)
  selection.removeAllRanges()
  selection.addRange(range)
  // The legacy copy command can work when fnOS is opened over plain HTTP.
  if (document.execCommand('copy')) {
    selection.removeAllRanges()
    notice.value = t('device.copied')
  } else {
    notice.value = t('device.selected')
  }
}

// 页内按钮与导航保持地址栏一致：刷新、收藏和浏览器前进后退都能回到同一入口。
function showSection(next: RequestedView, hash: string, replace = false): void {
  if (next !== 'project') projectNotice.value = ''
  navigated.value = true
  requestedView.value = next
  if (location.hash !== hash) {
    if (replace) history.replaceState(history.state, '', hash)
    else history.pushState(history.state, '', hash)
  }
}

function editProject(): void {
  projectError.value = ''
  projectNotice.value = ''
  projectPath.value = ''
  pickedPaths.value = []
  clearProjectDraft()
  showSection('project', '#authorization')
}

function openEngines(intent: EngineIntent = 'manage'): void {
  engineIntent.value = intent
  showSection('engines', '#configuration')
}

function continueSetup(target: 'engines' | 'project' | 'overview'): void {
  if (target === 'engines') {
    openEngines('check')
    return
  }
  if (target === 'project') {
    editProject()
    return
  }
  showSection('overview', '#overview')
}

function navigateSection(id: NavSection): void {
  if (id === 'authorization') {
    showSection('project', '#authorization')
    return
  }
  if (id === 'configuration') {
    openEngines('manage')
    return
  }
  showSection(id, `#${id}`)
}

function pickProject(path?: string): void {
  if (picking.value || action.value || statusError.value) return
  projectError.value = ''
  projectNotice.value = ''
  picking.value = true
  try {
    authorizeProject(path, projectPath.value)
  } catch {
    picking.value = false
    projectError.value = t('project.pickerFailed')
  }
}

function onPageShow(): void {
  // 浏览器后退从 bfcache 恢复页面时，解除跳转加载态避免按钮永久禁用。
  picking.value = false
}

function reviewProject(): void {
  projectError.value = ''
  projectNotice.value = ''
  const path = projectPath.value
  if (!path.startsWith('/') || path.includes('\0') || path.split('/').includes('..')) {
    projectError.value = t('project.pathInvalid')
    pathInput.value?.focus()
    return
  }
  confirmedPath.value = path
  dialogError.value = ''
  dialog.value?.showModal()
}

async function confirmProject(): Promise<void> {
  dialogError.value = ''
  const saved = await mutate('project', () => setProject(confirmedPath.value), t('project.saved'))
  if (!saved) {
    dialogError.value = actionError.value || statusError.value
    actionError.value = ''
    return
  }
  clearProjectDraft()
  projectNotice.value = ''
  const firstProject = requestedView.value !== 'project'
  showSection('overview', '#overview')
  dialog.value?.close()
  if (firstProject && view.value === 'project') return
  await nextTick()
  heading.value?.focus()
  if (!statusError.value) notice.value = t('project.saved')
}

function preventCancelDuringSave(event: Event): void {
  if (action.value === 'project') event.preventDefault()
}

function reviewRemoval(path: string): void {
  removalPath.value = path
  removalError.value = ''
  removalDialog.value?.showModal()
}

async function confirmRemoval(): Promise<void> {
  removalError.value = ''
  const path = removalPath.value
  const removed = await mutate('remove', () => removeProject(path), t('project.removed'))
  if (!removed) {
    removalError.value = actionError.value || statusError.value
    actionError.value = ''
    return
  }
  removalDialog.value?.close()
  removalPath.value = ''
  await nextTick()
  heading.value?.focus()
}

function preventCancelDuringRemoval(event: Event): void {
  if (action.value === 'remove') event.preventDefault()
}

function chooseStartup(mode: Status['startup']): void {
  if (!status.value?.engine_installed || status.value.startup === mode || serviceChanging.value) return
  void mutate('startup', () => setStartup(mode), t('startup.saved'))
}

async function updateService(next: 'start' | 'stop', event: MouseEvent): Promise<void> {
  const trigger = event.currentTarget
  await mutate(next, () => setService(next), t(next === 'start' ? 'service.startSent' : 'service.stopSent'))
  await nextTick()
  if (view.value === 'overview' && (document.activeElement === trigger || document.activeElement === document.body)) {
    serviceHeading.value?.focus()
  }
}

function syncNavigation(): void {
  const next = viewFromHash(location.hash)
  if (next) {
    if (next === 'engines' && requestedView.value !== next) engineIntent.value = 'manage'
    navigated.value = true
    requestedView.value = next
  } else if (!location.hash) {
    navigated.value = false
    requestedView.value = 'overview'
  }
}

function tick(): void {
  now.value = Date.now()
  if (document.hidden || action.value) return
  if (now.value >= nextStatusCheck) void refreshStatus()
  if (view.value === 'device' && waitingForDevice.value && now.value >= nextDeviceCheck) void refreshDevice()
}

onMounted(async () => {
  window.addEventListener('focus', tick)
  window.addEventListener('hashchange', syncNavigation)
  window.addEventListener('popstate', syncNavigation)
  window.addEventListener('pageshow', onPageShow)
  const result = readProjectAuthorization()
  if (result) {
    showSection('project', '#authorization')
    pickedPaths.value = result.paths
    projectPath.value = result.paths[0] ?? result.draft
    projectError.value = result.cancelled ? '' : result.error
    if (result.cancelled) projectNotice.value = pickCancelledText.value
    else if (!result.error && !result.renewPath) projectNotice.value = pickSelectedText.value
  } else {
    const draft = readProjectDraft()
    if (draft) projectPath.value = draft
  }
  const path = result?.renewPath
  if (path) {
    const saved = await mutate('project', () => renewProject(path), '')
    if (saved && !statusError.value) {
      const project = status.value?.projects.find(item => item.path === path)
      if (project?.authorized && project.writable) {
        notice.value = t(allProjectsUsable.value ? 'project.restored' : 'project.restoredMore', { path })
      } else {
        actionError.value = t('project.notConfirmed', { path })
      }
    }
  } else {
    await refreshStatus()
  }
  timer = window.setInterval(tick, 1_000)
})

onUnmounted(() => {
  window.clearInterval(timer)
  window.removeEventListener('focus', tick)
  window.removeEventListener('hashchange', syncNavigation)
  window.removeEventListener('popstate', syncNavigation)
  window.removeEventListener('pageshow', onPageShow)
})
</script>

<template>
  <a class="skip" href="#main">{{ t('app.skip') }}</a>
  <div id="consoleRoot">
    <SectionNav :active="view === 'engines' ? 'configuration' : view === 'project' ? 'authorization' : view === 'device' ? 'overview' : view" @navigate="navigateSection" />

    <main id="main" class="main-content" tabindex="-1">
      <header class="page-header">
        <div>
          <div class="page-brand"><span class="page-brand-icon" aria-hidden="true"><KimiIcon :size="24" /></span><span class="sr-only">Kimi Code</span></div>
          <h1 ref="heading" tabindex="-1">{{ pageTitle }}</h1>
          <p v-if="view === 'engines'" class="engine-intro">{{ t('app.desc.engines') }}</p>
          <p v-else-if="view === 'device'">{{ t('app.desc.device') }}</p>
          <p v-else-if="view === 'project'">{{ t('app.desc.project') }}</p>
          <p v-else-if="view === 'providers'">{{ t('app.desc.providers') }}</p>
          <p v-else-if="view === 'logs'">{{ t('app.desc.logs') }}</p>
        </div>
        <div class="header-actions">
          <button class="btn-outline btn-xs" type="button" :aria-label="t('header.aboutTitle')" :title="t('header.aboutTitle')" aria-haspopup="dialog" aria-controls="aboutDialog" @click="aboutDialog?.open()">
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/></svg>
            <span class="btn-label">{{ t('header.about') }}</span>
          </button>
          <button v-if="view === 'overview'" class="btn-outline btn-xs" type="button" :disabled="!!action || statusLoading" :aria-label="t('app.refreshStatus')" :title="t('app.refreshStatus')" @click="refreshStatus">
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M21 12a9 9 0 1 1-2.64-6.36M21 3v6h-6"/></svg>
            <span class="btn-label">{{ t('app.refreshStatus') }}</span>
          </button>
        </div>
      </header>

      <div v-if="statusError" class="notice notice-danger" role="alert">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
        <span>{{ statusError }}</span>
        <button class="btn-outline btn-sm" type="button" :disabled="statusLoading" @click="refreshStatus">{{ t(statusLoading ? 'app.retrying' : 'app.retry') }}</button>
      </div>
      <div v-if="actionError" class="notice notice-danger" role="alert">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
        <span>{{ actionError }}</span>
      </div>
      <div class="notice notice-info" role="status" aria-live="polite" :class="{ 'sr-only': !notice }">{{ notice }}</div>

      <SetupGuide
        v-if="showSetup && status && setupStep !== null"
        :step="setupStep"
        :active-view="view === 'engines' || view === 'project' ? view : 'overview'"
        :service-running="status.service === 'running'"
        :workspace-available="status.workspace_available"
        @continue="continueSetup"
      />
      <EnginesPanel v-if="view === 'engines'" :service="statusError ? undefined : service" :has-projects="canUseProject" :autostart="engineIntent === 'check'" @changed="refreshStatus" />
      <template v-else-if="view === 'providers' && status">
        <section class="card" aria-labelledby="startup-title">
          <h2 class="card-title-left" id="startup-title">{{ t('startup.title') }}</h2>
          <div class="startup-options" role="group" aria-labelledby="startup-title" aria-describedby="startup-help" :aria-busy="action === 'startup'">
            <button v-for="mode in (['follow', 'manual'] as const)" :key="mode" type="button"
              :class="status.engine_installed && status.startup === mode ? 'btn-primary' : 'btn-outline'"
              :aria-pressed="status.startup === mode" :disabled="!status.engine_installed || !!action || !!statusError || serviceChanging"
              @click="chooseStartup(mode)">{{ t(mode === 'follow' ? 'startup.follow' : 'startup.manual') }}</button>
          </div>
          <p class="card-note" id="startup-help">
            <template v-if="!status.engine_installed">{{ t('startup.needEngine') }}</template>
            <template v-else-if="action === 'startup'">{{ t('startup.saving') }}</template>
            <template v-else>{{ t(status.startup === 'follow' ? 'startup.followNote' : 'startup.manualNote') }}{{ t('startup.switchNote') }}</template>
          </p>
        </section>
        <ProvidersPanel :engine-installed="status.engine_installed" :engine-selected="Boolean(status.kimi_version)" />
      </template>

      <section v-else-if="view === 'device'" class="card" aria-labelledby="device-title">
        <div class="card-title">
          <h2 class="card-title-left" id="device-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="5" y="2" width="14" height="20" rx="2"/><path d="M10 18h4"/></svg>
            {{ t('device.title') }}
          </h2>
        </div>
        <div class="card-body">
          <div v-if="deviceError" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ deviceError }}</span>
          </div>
          <div v-if="expired" class="notice notice-warn" role="status">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>{{ t('device.expired') }}</span>
          </div>
          <div v-else-if="device?.state === 'error'" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ t('device.errorRetry', { error: device.error }) }}</span>
          </div>
          <template v-else-if="deviceCode && waitingForDevice">
            <p class="card-note">{{ t('device.copyHint') }}</p>
            <div class="code-strip">
              <div><span class="field-label">{{ t('device.userCode') }}</span><code ref="codeElement" class="user-code">{{ deviceCode.userCode }}</code></div>
              <button class="btn-outline btn-sm" type="button" @click="copyCode">{{ t('device.copy') }}</button>
            </div>
            <div class="address-action">
              <ActionLink :href="deviceCode.url" new-window>{{ t('device.openVerify') }}</ActionLink>
              <code class="card-note action-address">{{ deviceCode.url }}</code>
            </div>
            <p class="card-note">{{ t('device.waiting') }}<span v-if="expiresIn !== null">{{ t('device.remaining', { time: expirationLabel }) }}</span>。</p>
          </template>
          <p v-else-if="deviceLoading" class="card-note" role="status">{{ t('device.querying') }}</p>
          <p v-else-if="waitingForDevice" class="card-note">{{ t('device.waitConfirm') }}</p>
          <p v-else-if="device?.state === 'authenticated'" class="card-note">{{ t('device.syncing') }}</p>
          <p v-else class="card-note">{{ t('device.getFirst') }}</p>
        </div>
        <div class="card-actions">
          <button v-if="!waitingForDevice && device?.state !== 'authenticated'" class="btn-primary btn-sm" type="button" :disabled="!!action || !!statusError || deviceLoading" @click="requestDevice">
            {{ t(action === 'device' ? 'device.fetching' : expired || device?.state === 'error' ? 'device.getNew' : 'device.get') }}
          </button>
          <button class="btn-outline btn-sm" type="button" :disabled="!!action || deviceLoading || statusLoading" @click="checkLogin">{{ t('device.checkLogin') }}</button>
        </div>
        <p class="card-note">{{ t('device.sharedAccount') }}</p>
      </section>

      <section v-else-if="view === 'project'" class="card" aria-labelledby="project-title">
        <div class="card-title">
          <h2 class="card-title-left" id="project-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
            {{ t('project.title') }}
          </h2>
        </div>
        <div v-if="status?.projects.length" class="card-body">
          <div class="section-label" id="workspace-label">{{ t('project.authorized') }}</div>
          <ul class="workspace-list" aria-labelledby="workspace-label">
            <li v-for="(item, index) in status.projects" :key="item.path" class="info-row workspace-row">
              <code :id="`workspace-${index}`" dir="ltr">{{ item.path }}</code>
              <span class="workspace-state" :class="{ 'is-invalid': !item.authorized || !item.writable }">{{ t(!item.authorized ? 'project.state.needRenew' : item.writable ? 'project.state.writable' : 'project.state.unavailable') }}</span>
              <div class="workspace-actions">
                <button v-if="!item.authorized || !item.writable" class="btn-outline btn-sm renew" type="button" :disabled="picking || !!action || !!statusError" :aria-label="t('project.renewAria', { path: item.path })" @click="pickProject(item.path)">{{ t('project.renew') }}</button>
                <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" :aria-describedby="`workspace-${index}`" @click="reviewRemoval(item.path)">{{ t('project.removeAuth') }}</button>
              </div>
            </li>
          </ul>
          <p class="card-note">{{ t('project.switchNote') }}</p>
        </div>
        <form class="card-body" @submit.prevent="reviewProject">
          <div v-if="projectNotice" class="notice notice-info" role="status">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 8h.01"/></svg>
            <span>{{ projectNotice }}</span>
          </div>
          <div class="actions">
            <button class="btn-outline btn-sm" type="button" :disabled="picking || !!action || !!statusError" :aria-busy="picking" @click="pickProject()">{{ picking ? pickingLabel : t('project.pickDir') }}</button>
          </div>
          <p v-if="picking" class="card-note" role="status">{{ pickingHint }}</p>
          <div v-if="pickedPaths.length > 1" class="field">
            <label class="field-label" for="authorized-path">{{ t('project.currentPath') }}</label>
            <select id="authorized-path" v-model="projectPath">
              <option v-for="path in pickedPaths" :key="path" :value="path">{{ path }}</option>
            </select>
          </div>
          <div class="field">
            <label class="field-label" for="project-path">{{ t('project.nasPath') }}</label>
            <input id="project-path" ref="pathInput" v-model="projectPath" type="text" required autocomplete="off" spellcheck="false" autocapitalize="off" :placeholder="t('project.pathPlaceholder')" :aria-invalid="projectError ? 'true' : undefined" :aria-describedby="projectError ? 'path-help path-error' : 'path-help'" />
            <p id="path-help" class="card-note">{{ t('project.pathHelp') }}</p>
            <div v-if="projectError" id="path-error" class="notice notice-danger" role="alert">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
              <span>{{ projectError }}</span>
            </div>
          </div>
          <div class="notice notice-warn">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>{{ t('project.warn') }}</span>
          </div>
          <div class="card-actions">
            <button class="btn-primary btn-sm" type="submit" :disabled="!!action || !!statusError || serviceChanging">{{ t('project.confirmAdd') }}</button>
            <button v-if="status?.projects.length" class="btn-outline btn-sm" type="button" @click="navigateSection('overview')">{{ t('project.cancel') }}</button>
          </div>
          <p v-if="serviceChanging" class="card-note" role="status">{{ t('project.changing', { state: serviceLabels[service!] }) }}</p>
        </form>
      </section>

      <div v-else-if="view === 'overview' && status" class="grid">
        <section class="card" id="overview" aria-labelledby="service-title">
          <div class="card-title">
            <h2 class="card-title-left" id="service-title" ref="serviceHeading" tabindex="-1">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="2" y="2" width="20" height="8" rx="2"/><rect x="2" y="14" width="20" height="8" rx="2"/><path d="M6 6h.01M6 18h.01"/></svg>
              {{ t('overview.title') }}
            </h2>
            <span v-if="statusError" class="status-head"><span class="status-dot" aria-hidden="true"></span>{{ t('service.pending') }}</span>
            <span v-else class="status-head" :data-state="serviceState" role="status"><span class="status-dot" aria-hidden="true"></span>{{ serviceLabels[status.service] }}</span>
          </div>
          <div class="card-body">
            <p v-if="statusError" class="card-note">{{ t('overview.statusError') }}</p>
            <p v-else-if="status.native_web && status.workspace_available && canUseProject && status.service === 'running'" class="card-note">{{ t('overview.nativeRunning') }}</p>
            <p v-else-if="status.native_web && status.workspace_available && canUseProject && status.service === 'stopped'" class="card-note">{{ t('overview.nativeStopped') }}</p>
            <p v-else-if="status.workspace_available && status.service === 'stopped' && canUseProject" class="card-note">{{ t('overview.startToEnter') }}</p>
            <p v-else-if="status.service === 'starting' || status.service === 'stopping'" class="card-note">{{ t('overview.switching') }}</p>
            <p v-else-if="status.service === 'running' && canUseProject && status.workspace_available" class="card-note">{{ t(!allProjectsUsable ? 'overview.partialRunning' : 'overview.running') }}</p>
            <div v-else-if="!status.workspace_available" class="notice notice-warn" role="status">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
              <span>{{ status.workspace_message }}</span>
            </div>
            <p v-else-if="status.service === 'error'" class="card-note">{{ t('overview.error') }}</p>
            <p v-else class="card-note">{{ t('overview.needProject') }}</p>
            <dl v-if="metricTiles.length" class="stat-grid" :aria-label="t('overview.metrics.label')">
              <div v-for="tile in metricTiles" :key="tile.key" class="stat">
                <dt class="stat-label">{{ tile.label }}</dt>
                <dd class="stat-value">{{ tile.value }}</dd>
              </div>
            </dl>
            <div v-if="!statusError && status.service === 'running' && runtimeHealthIssue" class="health-status" data-testid="runtime-health" :data-level="runtimeHealth.level" :data-transient="runtimeHealth.transient_failed ? 'true' : 'false'">
              <div class="health-head">
                <span class="health-dot" aria-hidden="true"></span>
                <span class="health-kind">{{ t('health.kind') }}</span>
                <strong class="health-title" role="status" aria-live="polite" aria-atomic="true">{{ runtimeHealthTitle }}</strong>
              </div>
              <div class="health-details">
                <div class="health-meta">
                  <span>{{ runtimeHealthDuration }}</span>
                  <span v-if="runtimeHealth.failures > 0">{{ t('health.failures', { count: runtimeHealth.failures }) }}</span>
                  <span v-if="runtimeHealth.http_status !== null">HTTP {{ runtimeHealth.http_status }}</span>
                  <span v-if="runtimeHealth.probe_ms > 0">{{ t('health.probeElapsed', { ms: runtimeHealth.probe_ms }) }}</span>
                </div>
                <p v-if="runtimeHealthReason" class="health-reason">{{ t('health.reasonLabel', { reason: runtimeHealthReason }) }}</p>
                <p v-if="runtimeHealthAdvice" class="health-advice">{{ runtimeHealthAdvice }}</p>
              </div>
            </div>
          </div>
          <div class="card-actions">
            <ActionLink v-if="canOpen && !status.native_web" :href="WORKSPACE_URL" variant="primary">{{ t('overview.enter') }}</ActionLink>
            <button v-if="status.workspace_available && (status.service === 'stopped' || status.service === 'error')" class="btn-primary btn-sm" type="button" :disabled="!!action || !!statusError || !canUseProject" @click="updateService('start', $event)">
              {{ t(action === 'start' ? 'service.starting2' : 'service.start') }}
            </button>
            <button v-if="status.service !== 'stopped'" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError || status.service === 'stopping'" @click="updateService('stop', $event)">
              {{ t(action === 'stop' ? 'service.stopping2' : 'service.stop') }}
            </button>
            <button v-if="!canUseProject" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="editProject">{{ t(status.projects.length ? 'project.reauthWorkspaces' : 'project.addWorkspace') }}</button>
          </div>
        </section>

        <section class="card" aria-labelledby="deploy-title">
          <div class="card-title">
            <h2 class="card-title-left" id="deploy-title">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4.5 16.5c-1.5 1.26-2 5-2 5s3.74-.5 5-2c.71-.84.7-2.13-.09-2.91a2.18 2.18 0 0 0-2.91-.09zM12 15l-3-3a22 22 0 0 1 2-3.95A12.88 12.88 0 0 1 22 2c0 2.72-.78 7.5-6 11a22.35 22.35 0 0 1-4 2z"/></svg>
              {{ t('overview.versionCard') }}
            </h2>
            <button type="button" class="btn-outline btn-xs" :disabled="!!action || !!statusError" @click="openEngines('manage')">{{ t('overview.manage') }}</button>
          </div>
          <div class="card-body">
            <div class="info-row">
              <span class="info-label">{{ t('overview.currentVersion') }}</span>
              <strong class="engine-version">{{ status.kimi_version || t('overview.notInstalled') }}</strong>
            </div>
            <div v-if="status.web_source" class="info-row">
              <span class="info-label">{{ t('overview.workbenchPage') }}</span>
              <span v-if="status.web_source === 'npm'">{{ t('overview.webNpm', { version: status.kimi_version }) }}</span>
              <span v-else-if="status.web_source === 'native'">{{ t('overview.webNative') }}</span>
              <span v-else>{{ t('overview.webCompat') }}</span>
            </div>
            <div v-if="!status.engine_installed" class="notice notice-info">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 3 4 7.5v9L12 21l8-4.5v-9Z"/><path d="m4 7.5 8 4.5 8-4.5"/><path d="M12 12v9"/></svg>
              <span>{{ t('overview.notEnabled') }}</span>
            </div>
          </div>
          <div class="card-actions">
            <button type="button" class="btn-primary btn-sm" :disabled="!!action || !!statusError" @click="openEngines('check')">{{ t('overview.checkUpdate') }}</button>
          </div>
        </section>

        <WebAccessPanel :native-web="status.native_web" :can-open="canOpen" @changed="refreshStatus" :stopped="!action && !statusError && (status.service === 'stopped' || status.service === 'error')" />

        <section class="card" aria-labelledby="instance-title">
          <div class="card-title">
            <h2 class="card-title-left" id="instance-title">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="8" r="4"/><path d="M4 21v-1a7 7 0 0 1 14 0v1"/></svg>
              {{ t('overview.appInfo') }}
            </h2>
          </div>
          <div class="card-body">
            <div class="info-row"><span class="info-label">{{ t('overview.admin') }}</span><strong class="info-val">{{ currentAdmin?.username }}</strong></div>
            <div class="info-row"><span class="info-label">{{ t('overview.account') }}</span><span class="info-val is-text" :class="{ 'is-muted': !status.authenticated }">{{ t(status.authenticated ? 'overview.signedIn' : 'overview.signedOut') }}</span></div>
            <div v-if="appVersion" class="info-row"><span class="info-label">{{ t('overview.appVersion') }}</span><strong class="info-val">{{ appVersion }}</strong></div>
            <p v-if="appVersion" class="card-note">{{ t('overview.appVersionNote') }}</p>
            <div class="actions">
              <button v-if="!status.authenticated" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="showSection('device', '#device')">{{ t('overview.login') }}</button>
              <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="showSection('providers', '#providers')">{{ t('overview.providers') }}</button>
            </div>
            <p class="section-label">{{ t('overview.recentErrors') }}</p>
            <div v-if="status.error" class="notice notice-warn">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
              <span>{{ status.error_detail ? `${status.error}（${status.error_detail}）` : status.error }}</span>
            </div>
            <p v-else class="card-note">{{ t(statusError ? 'overview.cannotQuery' : 'overview.noErrors') }}</p>
            <div v-if="status.error" class="actions">
              <button class="btn-outline btn-sm" type="button" @click="navigateSection('logs')">{{ t('overview.viewLogs') }}</button>
            </div>
          </div>
        </section>
      </div>

      <section v-else-if="view === 'logs'" class="card log-panel" aria-labelledby="log-title">
        <div class="card-title">
          <h2 class="card-title-left" id="log-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="4" y="3" width="16" height="18" rx="2"/><path d="M8 8h8M8 12h8m-8 4h5"/></svg>
            {{ t('logs.title') }}
          </h2>
          <div class="card-title-actions">
            <button class="btn-outline btn-sm" type="button" :disabled="logsLoading" @click="refreshLogs">{{ t(logsLoading ? 'logs.loading' : 'logs.refreshLogs') }}</button>
            <ActionLink :href="engineLogUrl">{{ t('logs.download') }}</ActionLink>
            <label class="log-autoscroll"><input v-model="autoScrollLogs" type="checkbox" />{{ t('logs.autoScroll') }}</label>
          </div>
        </div>
        <div class="card-body">
          <p class="card-note">{{ t('logs.note') }}</p>
          <div v-if="status?.error" class="notice notice-warn">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>{{ status.error_detail ? `${status.error}（${status.error_detail}）` : status.error }}</span>
          </div>
          <div v-if="logsError" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ logsError }}</span>
          </div>
          <p v-if="logConnectionLabel" class="card-note" role="status">{{ logConnectionLabel }}</p>
          <div v-if="liveLogs.length" ref="logListEl" class="log-list" role="log" aria-live="polite" :aria-label="t('logs.live')" tabindex="0">
            <p v-for="(entry, index) in liveLogs" :key="index" class="log-line" :class="logLevel(entry.text)">
              <span v-if="entry.time" class="log-time">{{ entry.time }}</span>
              <span class="log-text">{{ entry.text }}</span>
              <span v-if="entry.count > 1" class="log-repeat">{{ t('logs.repeat', { count: entry.count }) }}</span>
            </p>
          </div>
          <p v-else-if="logsLoading" class="card-note" role="status">{{ t('logs.reading') }}</p>
          <div v-else-if="!logsError" class="empty">
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 6h16M4 12h16M4 18h9"/></svg>
            <p class="empty-title">{{ t('logs.empty') }}</p>
            <p class="card-note">{{ t('logs.emptyNote') }}</p>
          </div>
        </div>
      </section>
    </main>
  </div>

  <dialog ref="dialog" class="dialog-confirm" aria-labelledby="confirm-project-title" aria-describedby="confirm-project-description" @cancel="preventCancelDuringSave">
    <div class="modal-title" id="confirm-project-title">{{ t(existingWorkspace ? 'project.confirmExisting' : 'project.confirmNew') }}</div>
    <div id="confirm-project-description">
      <p v-if="needsRenewal" class="modal-msg">{{ t('project.renewMsg') }}</p>
      <p v-else class="modal-msg">{{ t(existingWorkspace ? 'project.existingMsg' : 'project.newMsg') }}</p>
      <code class="project-path">{{ confirmedPath }}</code>
      <p class="modal-msg">{{ t('project.modelMsg') }}</p>
    </div>
    <div v-if="dialogError" class="notice notice-danger" role="alert">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
      <span>{{ dialogError }}</span>
    </div>
    <div class="modal-actions">
      <form method="dialog"><button autofocus class="btn-outline" type="submit" :disabled="action === 'project'">{{ t('project.cancel') }}</button></form>
      <button class="btn-primary" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="confirmProject">{{ t(action === 'project' ? 'project.saving' : existingWorkspace ? 'project.confirmBtn' : 'project.confirmAddBtn') }}</button>
    </div>
  </dialog>

  <AboutDialog ref="aboutDialog" :app-version="appVersion" :status="status" />

  <dialog ref="removalDialog" class="dialog-confirm" aria-labelledby="remove-project-title" aria-describedby="remove-project-description" @cancel="preventCancelDuringRemoval">
    <div class="modal-title" id="remove-project-title">{{ t('project.confirmRemoveTitle') }}</div>
    <div id="remove-project-description">
      <p class="modal-msg">{{ t('project.removeMsg') }}</p>
      <code class="project-path">{{ removalPath }}</code>
    </div>
    <div v-if="removalError" class="notice notice-danger" role="alert">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
      <span>{{ removalError }}</span>
    </div>
    <div class="modal-actions">
      <form method="dialog"><button autofocus class="btn-outline" type="submit" :disabled="action === 'remove'">{{ t('project.cancel') }}</button></form>
      <button class="btn-danger" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="confirmRemoval">{{ t(action === 'remove' ? 'project.removing' : 'project.confirmRemoveBtn') }}</button>
    </div>
  </dialog>
</template>

<style scoped>
.health-status {
  min-width: 0;
  padding: 10px var(--sp-3);
  border: 1px solid transparent;
  border-radius: var(--r-sm);
  font-size: var(--fs-footnote1);
  line-height: 1.6;
  overflow-wrap: break-word;
}
.health-status[data-level="ok"] {
  background: var(--token-bg);
  border-color: var(--divider);
}
.health-status[data-level="slow"] {
  background: var(--warning-bg);
  border-color: var(--warning-border);
}
.health-status[data-level="unresponsive"] {
  background: var(--health-orange-bg);
  border-color: var(--health-orange-border);
}
.health-status[data-level="stalled"] {
  background: var(--danger-bg);
  border-color: var(--danger-border);
}
.health-head {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 2px var(--sp-2);
  min-width: 0;
}
.health-dot {
  width: 9px;
  height: 9px;
  border-radius: 50%;
  flex: none;
  background: var(--success);
}
.health-status[data-level="slow"] .health-dot {
  background: var(--warning);
}
.health-status[data-level="unresponsive"] .health-dot {
  background: var(--health-orange);
}
.health-status[data-level="stalled"] .health-dot {
  background: var(--danger-text);
}
.health-kind {
  color: var(--text-sub);
}
.health-title {
  color: var(--text-main);
  font-size: var(--fs-body2);
  font-weight: 600;
}
.health-details {
  margin-top: var(--sp-1);
  min-width: 0;
}
.health-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 2px var(--sp-3);
  color: var(--text-sub);
}
.health-reason,
.health-advice {
  margin-top: 2px;
  color: var(--text-main);
  text-wrap: pretty;
}
@media (forced-colors: active) {
  .health-status {
    border-color: CanvasText;
  }
  .health-dot {
    background: CanvasText;
  }
}
</style>
