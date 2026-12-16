<script setup lang="ts">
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
import ActionLink from './components/ActionLink.vue'
import KimiIcon from './views/KimiIcon.vue'
import { authorizeProject, readProjectAuthorization } from './projectPicker'
import { getSetupStep } from './setup'

type View = 'engines' | 'overview' | 'device' | 'project' | 'providers' | 'logs' | 'waiting' | 'unavailable'
type Action = 'device' | 'project' | 'remove' | 'start' | 'stop' | 'startup'
type EngineIntent = 'check' | 'manage'
type NavSection = 'overview' | 'configuration' | 'providers' | 'authorization' | 'logs'
type RequestedView = 'overview' | 'device' | 'project' | 'providers' | 'logs' | 'engines'

function viewFromHash(hash: string): RequestedView | null {
  if (hash === '#configuration') return 'engines'
  if (hash === '#providers') return 'providers'
  if (hash === '#authorization') return 'project'
  if (hash === '#logs') return 'logs'
  if (hash === '#overview') return 'overview'
  if (hash === '#device') return 'device'
  return null
}

const titles: Record<View, string> = {
  engines: '服务版本', overview: '服务概览', device: '登录 Kimi', project: '项目授权', providers: '高级配置',
  logs: '管理日志', waiting: '正在加载管理状态', unavailable: '无法获取管理状态',
}
const serviceLabels: Record<ServiceState, string> = {
  stopped: '已停止', starting: '启动中', running: '运行中', stopping: '停止中', error: '运行异常',
}
// 外壳版本由构建脚本从 app/manifest 注入；本地未注入时隐藏该行，不显示占位版本。
const appVersion = String(import.meta.env.VITE_APP_VERSION ?? '')

const status = ref<Status | null>(null)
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
  idle: '', connecting: '正在连接实时日志…', connected: '实时连接正常',
  reconnecting: '连接中断，正在重连…', closed: '实时连接已关闭，请刷新日志重试。',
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
const view = computed<View>(() => {
  if (!status.value) return statusError.value ? 'unavailable' : 'waiting'
  if (!navigated.value) {
    if (setupStep.value === 0) return 'engines'
    if (setupStep.value === 1) return 'project'
  }
  return requestedView.value
})
const service = computed(() => status.value?.service)
const existingWorkspace = computed(() => status.value?.projects.find(project => project.path === confirmedPath.value))
const needsRenewal = computed(() => existingWorkspace.value && (!existingWorkspace.value.authorized || !existingWorkspace.value.writable))
const serviceChanging = computed(() => service.value === 'starting' || service.value === 'stopping')
const canUseProject = computed(() => !!status.value?.projects.length && status.value.projects.every(project => project.authorized && project.writable))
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
  return `${Math.floor(seconds / 60)} 分 ${String(seconds % 60).padStart(2, '0')} 秒`
})
const showSetup = computed(() => setupStep.value !== null && (view.value === 'engines' || view.value === 'project' || view.value === 'overview'))
const pageTitle = computed(() => {
  if (showSetup.value && view.value === 'engines') return '安装 Kimi Code'
  if (showSetup.value && view.value === 'project' && !status.value?.projects.length) return '新增工作区'
  return titles[view.value]
})
const serviceState = computed(() => {
  if (statusError.value) return ''
  const state = status.value?.service
  return state === 'running' ? 'running' : state === 'starting' || state === 'stopping' ? 'degraded' : 'stopped'
})

watch(pageTitle, title => { document.title = `${title} · Kimi Code` }, { immediate: true })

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
  try {
    await navigator.clipboard.writeText(code)
    notice.value = '已复制用户码。'
  } catch {
    const selection = getSelection()
    if (!selection || !codeElement.value) return
    const range = document.createRange()
    range.selectNodeContents(codeElement.value)
    selection.removeAllRanges()
    selection.addRange(range)
    // The legacy copy command can work when fnOS is opened over plain HTTP.
    if (document.execCommand('copy')) {
      selection.removeAllRanges()
      notice.value = '已复制用户码。'
    } else {
      notice.value = '已选中用户码，请使用浏览器快捷方式复制。'
    }
  }
}

// 页内按钮与导航保持地址栏一致：刷新、收藏和浏览器前进后退都能回到同一入口。
function showSection(next: RequestedView, hash: string, replace = false): void {
  navigated.value = true
  requestedView.value = next
  if (location.hash !== hash) {
    if (replace) history.replaceState(history.state, '', hash)
    else history.pushState(history.state, '', hash)
  }
}

function editProject(): void {
  projectError.value = ''
  projectPath.value = ''
  pickedPaths.value = []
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
  projectError.value = ''
  try {
    authorizeProject(path)
  } catch {
    projectError.value = '无法打开飞牛目录选择器，请先在飞牛应用权限中授权目录，再手动输入绝对路径。'
  }
}

function reviewProject(): void {
  projectError.value = ''
  const path = projectPath.value
  if (!path.startsWith('/') || path.includes('\0') || path.split('/').includes('..')) {
    projectError.value = '请输入以 / 开头的 NAS 绝对路径（如 /vol1/1000/代码/家庭网站），且不能包含上级目录（..）。'
    pathInput.value?.focus()
    return
  }
  confirmedPath.value = path
  dialogError.value = ''
  dialog.value?.showModal()
}

async function confirmProject(): Promise<void> {
  dialogError.value = ''
  const saved = await mutate('project', () => setProject(confirmedPath.value), '已保存工作区授权，原有工作区保持不变。')
  if (!saved) {
    dialogError.value = actionError.value || statusError.value
    actionError.value = ''
    return
  }
  const firstProject = requestedView.value !== 'project'
  showSection('overview', '#overview')
  dialog.value?.close()
  if (firstProject && view.value === 'project') return
  await nextTick()
  heading.value?.focus()
  if (!statusError.value) notice.value = '已保存工作区授权，原有工作区保持不变。'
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
  const removed = await mutate('remove', () => removeProject(path), '已移除工作区授权，目录及文件均未改动。')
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
  void mutate('startup', () => setStartup(mode), '启动方式已保存，下次启动应用时生效。')
}

async function updateService(next: 'start' | 'stop', event: MouseEvent): Promise<void> {
  const trigger = event.currentTarget
  await mutate(next, () => setService(next), next === 'start' ? '已发送服务启动指令。' : '已发送服务停止指令。')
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
  const result = readProjectAuthorization()
  if (result) {
    showSection('project', '#authorization')
    pickedPaths.value = result.paths
    projectPath.value = result.paths[0] ?? ''
    projectError.value = result.error
  }
  const path = result?.renewPath
  if (path) {
    const saved = await mutate('project', () => renewProject(path), '')
    if (saved && !statusError.value) {
      const project = status.value?.projects.find(item => item.path === path)
      if (project?.authorized && project.writable) {
        notice.value = canUseProject.value
          ? `工作区已恢复读写权限：${path}`
          : `工作区已恢复读写权限：${path}。请检查列表中其他不可用的目录。`
      } else {
        actionError.value = `未能确认工作区可读写，请检查飞牛应用权限和目录状态：${path}`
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
})
</script>

<template>
  <a class="skip" href="#main">跳到主要内容</a>
  <div id="consoleRoot">
    <SectionNav :active="view === 'engines' ? 'configuration' : view === 'project' ? 'authorization' : view === 'device' ? 'overview' : view" @navigate="navigateSection" />

    <main id="main" class="main-content" tabindex="-1">
      <header class="page-header">
        <div>
          <div class="page-brand"><span class="page-brand-icon" aria-hidden="true"><KimiIcon :size="24" /></span><span class="sr-only">Kimi Code</span></div>
          <h1 ref="heading" tabindex="-1">{{ pageTitle }}</h1>
          <p v-if="view === 'engines'" class="engine-intro">在线下载官方版本，校验通过后可选择启用。</p>
          <p v-else-if="view === 'device'">使用 Kimi 账号登录并授权此 NAS 设备。</p>
          <p v-else-if="view === 'project'">仅已授权的目录可供 Kimi 读取和修改项目文件。</p>
          <p v-else-if="view === 'providers'">管理启动方式、自定义模型供应商与工具能力。</p>
          <p v-else-if="view === 'logs'">查看管理服务的近期运行事件与异常记录。</p>
        </div>
        <button v-if="view === 'overview'" class="btn-outline btn-xs" type="button" :disabled="!!action || statusLoading" @click="refreshStatus">刷新状态</button>
      </header>

      <div v-if="statusError" class="notice notice-danger" role="alert">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
        <span>{{ statusError }}</span>
        <button class="btn-outline btn-sm" type="button" :disabled="statusLoading" @click="refreshStatus">{{ statusLoading ? '重试中…' : '重试' }}</button>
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
          <h2 class="card-title-left" id="startup-title">Kimi 服务启动方式</h2>
          <div class="startup-options" role="group" aria-labelledby="startup-title" aria-describedby="startup-help" :aria-busy="action === 'startup'">
            <button v-for="mode in (['follow', 'manual'] as const)" :key="mode" type="button"
              :class="status.engine_installed && status.startup === mode ? 'btn-primary' : 'btn-outline'"
              :aria-pressed="status.startup === mode" :disabled="!status.engine_installed || !!action || !!statusError || serviceChanging"
              @click="chooseStartup(mode)">{{ mode === 'follow' ? '跟随应用启动' : '手动启动' }}</button>
          </div>
          <p class="card-note" id="startup-help">
            <template v-if="!status.engine_installed">请先在「服务版本」下载并启用 Kimi Code，之后即可选择启动方式。</template>
            <template v-else-if="action === 'startup'">正在保存启动方式…</template>
            <template v-else>{{ status.startup === 'follow' ? '飞牛启动应用时，Kimi 服务通过自检后自动运行。' : '请在「服务概览」手动启动 Kimi 服务，通过自检后运行。' }}切换方式不影响当前服务。</template>
          </p>
        </section>
        <ProvidersPanel :engine-installed="status.engine_installed" :engine-selected="Boolean(status.kimi_version)" />
      </template>

      <section v-else-if="view === 'device'" class="card" aria-labelledby="device-title">
        <div class="card-title">
          <h2 class="card-title-left" id="device-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="5" y="2" width="14" height="20" rx="2"/><path d="M10 18h4"/></svg>
            设备验证码
          </h2>
        </div>
        <div class="card-body">
          <div v-if="deviceError" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ deviceError }}</span>
          </div>
          <div v-if="expired" class="notice notice-warn" role="status">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>验证码已过期，请重新获取。</span>
          </div>
          <div v-else-if="device?.state === 'error'" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ device.error }} 请重新获取验证码。</span>
          </div>
          <template v-else-if="deviceCode && waitingForDevice">
            <p class="card-note">复制用户码后，在 Kimi 验证页输入它，完成账号授权。</p>
            <div class="code-strip">
              <div><span class="field-label">用户码</span><code ref="codeElement" class="user-code">{{ deviceCode.userCode }}</code></div>
              <button class="btn-outline btn-sm" type="button" @click="copyCode">复制用户码</button>
            </div>
            <div class="address-action">
              <ActionLink :href="deviceCode.url" new-window>打开 Kimi 验证页</ActionLink>
              <code class="card-note action-address">{{ deviceCode.url }}</code>
            </div>
            <p class="card-note">等待 Kimi 确认授权<span v-if="expiresIn !== null">，剩余 {{ expirationLabel }}</span>。</p>
          </template>
          <p v-else-if="deviceLoading" class="card-note" role="status">正在查询登录状态…</p>
          <p v-else-if="waitingForDevice" class="card-note">正在等待授权确认，请稍候。</p>
          <p v-else-if="device?.state === 'authenticated'" class="card-note">已收到授权结果，正在同步登录状态…</p>
          <p v-else class="card-note">获取一次性设备码后，在 Kimi 验证页面完成账号授权登录。</p>
        </div>
        <div class="card-actions">
          <button v-if="!waitingForDevice && device?.state !== 'authenticated'" class="btn-primary btn-sm" type="button" :disabled="!!action || !!statusError || deviceLoading" @click="requestDevice">
            {{ action === 'device' ? '正在获取…' : expired || device?.state === 'error' ? '获取新验证码' : '获取验证码' }}
          </button>
          <button class="btn-outline btn-sm" type="button" :disabled="!!action || deviceLoading || statusLoading" @click="checkLogin">检查登录状态</button>
        </div>
        <p class="card-note">工作台共用此账号凭证；如需配置自定义模型供应商及 API Key，请前往“高级配置”。</p>
      </section>

      <section v-else-if="view === 'project'" class="card" aria-labelledby="project-title">
        <div class="card-title">
          <h2 class="card-title-left" id="project-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z"/></svg>
            工作区目录
          </h2>
        </div>
        <div v-if="status?.projects.length" class="card-body">
          <div class="section-label" id="workspace-label">已授权工作区</div>
          <ul class="workspace-list" aria-labelledby="workspace-label">
            <li v-for="(item, index) in status.projects" :key="item.path" class="info-row workspace-row">
              <code :id="`workspace-${index}`" dir="ltr">{{ item.path }}</code>
              <span class="workspace-state" :class="{ 'is-invalid': !item.authorized || !item.writable }">{{ !item.authorized ? '需重新授权' : item.writable ? '可读写' : '目录不可用' }}</span>
              <div class="workspace-actions">
                <button v-if="!item.authorized || !item.writable" class="btn-outline btn-sm renew" type="button" :disabled="!!action || !!statusError" :aria-label="`重新授权 ${item.path}`" @click="pickProject(item.path)">重新授权</button>
                <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" :aria-describedby="`workspace-${index}`" @click="reviewRemoval(item.path)">移除授权</button>
              </div>
            </li>
          </ul>
          <p class="card-note">在 Kimi 工作台中切换目录。移除授权会保留目录和文件。</p>
        </div>
        <form class="card-body" @submit.prevent="reviewProject">
          <div class="actions">
            <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="pickProject()">从飞牛选择目录</button>
          </div>
          <div v-if="pickedPaths.length > 1" class="field">
            <label class="field-label" for="authorized-path">本次授权的目录</label>
            <select id="authorized-path" v-model="projectPath">
              <option v-for="path in pickedPaths" :key="path" :value="path">{{ path }}</option>
            </select>
          </div>
          <div class="field">
            <label class="field-label" for="project-path">NAS 绝对路径</label>
            <input id="project-path" ref="pathInput" v-model="projectPath" type="text" required autocomplete="off" spellcheck="false" autocapitalize="off" placeholder="/vol1/1000/代码/家庭网站" :aria-invalid="projectError ? 'true' : undefined" :aria-describedby="projectError ? 'path-help path-error' : 'path-help'" />
            <p id="path-help" class="card-note">如目录选择器不可用，请先在飞牛应用权限中授权该目录，再于此处手动输入绝对路径。</p>
            <div v-if="projectError" id="path-error" class="notice notice-danger" role="alert">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
              <span>{{ projectError }}</span>
            </div>
          </div>
          <div class="notice notice-warn">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>执行任务时，工作区内的代码、文件与命令输出可能会发送至 Kimi 模型，请确认该目录适合此用途。</span>
          </div>
          <div class="card-actions">
            <button class="btn-primary btn-sm" type="submit" :disabled="!!action || !!statusError || serviceChanging">核对并新增工作区</button>
            <button v-if="status?.projects.length" class="btn-outline btn-sm" type="button" @click="navigateSection('overview')">取消</button>
          </div>
          <p v-if="serviceChanging" class="card-note" role="status">服务当前处于{{ serviceLabels[service!] }}状态，请等待完成后再保存。</p>
        </form>
      </section>

      <div v-else-if="view === 'overview' && status" class="grid">
        <section class="card" id="overview" aria-labelledby="service-title">
          <div class="card-title">
            <h2 class="card-title-left" id="service-title" ref="serviceHeading" tabindex="-1">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="2" y="2" width="20" height="8" rx="2"/><rect x="2" y="14" width="20" height="8" rx="2"/><path d="M6 6h.01M6 18h.01"/></svg>
              Kimi 服务
            </h2>
            <span v-if="statusError" class="status-head"><span class="status-dot" aria-hidden="true"></span>状态待刷新</span>
            <span v-else class="status-head" :data-state="serviceState" role="status"><span class="status-dot" aria-hidden="true"></span>{{ serviceLabels[status.service] }}</span>
          </div>
          <div class="card-body">
            <p v-if="statusError" class="card-note">暂时无法获取服务状态，请点击右上角“刷新状态”重试。</p>
            <p v-else-if="status.native_web && status.workspace_available && canUseProject && status.service === 'running'" class="card-note">原生版正在运行，请从下方「Kimi Web 内网访问」打开原生 Web。</p>
            <p v-else-if="status.native_web && status.workspace_available && canUseProject && status.service === 'stopped'" class="card-note">启动服务后，通过下方内网地址访问原生 Web。</p>
            <p v-else-if="status.workspace_available && status.service === 'stopped' && canUseProject" class="card-note">启动后即可进入工作台，无需重复登录。</p>
            <p v-else-if="status.service === 'starting' || status.service === 'stopping'" class="card-note">服务状态切换中，请稍候…</p>
            <p v-else-if="status.service === 'running' && canUseProject && status.workspace_available" class="card-note">服务运行正常，可随时进入工作台。</p>
            <div v-else-if="!status.workspace_available" class="notice notice-warn" role="status">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
              <span>{{ status.workspace_message }}</span>
            </div>
            <p v-else-if="status.service === 'error'" class="card-note">服务运行异常，请前往“管理日志”排查；若旧实例仍在运行，请先点击“停止服务”。</p>
            <p v-else class="card-note">部分工作区缺少读写权限或授权已失效，请前往“项目授权”检查。</p>
          </div>
          <div class="card-actions">
            <ActionLink v-if="canOpen && !status.native_web" :href="WORKSPACE_URL" variant="primary">进入工作台</ActionLink>
            <button v-if="status.workspace_available && (status.service === 'stopped' || status.service === 'error')" class="btn-primary btn-sm" type="button" :disabled="!!action || !!statusError || !canUseProject" @click="updateService('start', $event)">
              {{ action === 'start' ? '启动中…' : '启动服务' }}
            </button>
            <button v-if="status.service !== 'stopped'" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError || status.service === 'stopping'" @click="updateService('stop', $event)">
              {{ action === 'stop' ? '停止中…' : '停止服务' }}
            </button>
            <button v-if="!canUseProject" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="editProject">{{ status.projects.length ? '重新授权工作区' : '新增工作区' }}</button>
          </div>
        </section>

        <section class="card" aria-labelledby="deploy-title">
          <div class="card-title">
            <h2 class="card-title-left" id="deploy-title">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4.5 16.5c-1.5 1.26-2 5-2 5s3.74-.5 5-2c.71-.84.7-2.13-.09-2.91a2.18 2.18 0 0 0-2.91-.09zM12 15l-3-3a22 22 0 0 1 2-3.95A12.88 12.88 0 0 1 22 2c0 2.72-.78 7.5-6 11a22.35 22.35 0 0 1-4 2z"/></svg>
              服务版本
            </h2>
            <button type="button" class="btn-outline btn-xs" :disabled="!!action || !!statusError" @click="openEngines('manage')">管理</button>
          </div>
          <div class="card-body">
            <div class="info-row">
              <span class="info-label">当前版本</span>
              <strong class="engine-version">{{ status.kimi_version || '尚未安装' }}</strong>
            </div>
            <div v-if="status.web_source" class="info-row">
              <span class="info-label">工作台页面</span>
              <span v-if="status.web_source === 'npm'">官方 Web {{ status.kimi_version }}</span>
              <span v-else-if="status.web_source === 'native'">原生 Web · 独立端口</span>
              <span v-else>兼容页面 · 未随服务更新</span>
            </div>
            <div v-if="!status.engine_installed" class="notice notice-info">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 3 4 7.5v9L12 21l8-4.5v-9Z"/><path d="m4 7.5 8 4.5 8-4.5"/><path d="M12 12v9"/></svg>
              <span>尚未启用 Kimi Code。请在服务版本页下载并启用所需版本。</span>
            </div>
          </div>
          <div class="card-actions">
            <button type="button" class="btn-primary btn-sm" :disabled="!!action || !!statusError" @click="openEngines('check')">检查官方更新</button>
          </div>
        </section>

        <WebAccessPanel :native-web="status.native_web" :can-open="canOpen" @changed="refreshStatus" :stopped="!action && !statusError && (status.service === 'stopped' || status.service === 'error')" />

        <section class="card" aria-labelledby="instance-title">
          <div class="card-title">
            <h2 class="card-title-left" id="instance-title">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="8" r="4"/><path d="M4 21v-1a7 7 0 0 1 14 0v1"/></svg>
              应用信息
            </h2>
          </div>
          <div class="card-body">
            <div class="info-row"><span class="info-label">当前管理员</span><strong class="info-val">{{ currentAdmin?.username }}</strong></div>
            <div class="info-row"><span class="info-label">Kimi 账号</span><span class="info-val is-text" :class="{ 'is-muted': !status.authenticated }">{{ status.authenticated ? '已登录' : '未登录（可在管理页或工作台登录）' }}</span></div>
            <div v-if="appVersion" class="info-row"><span class="info-label">应用版本</span><strong class="info-val">{{ appVersion }}</strong></div>
            <p v-if="appVersion" class="card-note">飞牛应用与 Kimi Code 服务版本独立更新；升级应用会保留已启用的服务版本。</p>
            <div class="actions">
              <button v-if="!status.authenticated" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="showSection('device', '#device')">账号登录（可选）</button>
              <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="showSection('providers', '#providers')">自定义供应商</button>
            </div>
            <p class="section-label">最近错误</p>
            <div v-if="status.error" class="notice notice-warn">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
              <span>{{ status.error }}</span>
            </div>
            <p v-else class="card-note">{{ statusError ? '暂时无法查询。' : '暂无异常记录。' }}</p>
            <div v-if="status.error" class="actions">
              <button class="btn-outline btn-sm" type="button" @click="navigateSection('logs')">查看管理日志</button>
            </div>
          </div>
        </section>
      </div>

      <section v-else-if="view === 'logs'" class="card log-panel" aria-labelledby="log-title">
        <div class="card-title">
          <h2 class="card-title-left" id="log-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="4" y="3" width="16" height="18" rx="2"/><path d="M8 8h8M8 12h8m-8 4h5"/></svg>
            最近日志
          </h2>
          <div class="card-title-actions">
            <button class="btn-outline btn-sm" type="button" :disabled="logsLoading" @click="refreshLogs">{{ logsLoading ? '读取中…' : '刷新日志' }}</button>
            <ActionLink :href="engineLogUrl">下载 Kimi 日志</ActionLink>
            <label class="log-autoscroll"><input v-model="autoScrollLogs" type="checkbox" />自动滚动</label>
          </div>
        </div>
        <div class="card-body">
          <p class="card-note">日志仅记录运维所需信息，不包含内部令牌、账号凭证与访问密码；管理操作失败会记下路由、状态与原因。Kimi 日志按凭据形态脱敏后下载，最多包含末尾 8 MB。</p>
          <div v-if="status?.error" class="notice notice-warn">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>{{ status.error }}</span>
          </div>
          <div v-if="logsError" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ logsError }}</span>
          </div>
          <p v-if="logConnectionLabel" class="card-note" role="status">{{ logConnectionLabel }}</p>
          <div v-if="liveLogs.length" ref="logListEl" class="log-list" role="log" aria-live="polite" aria-label="实时日志内容" tabindex="0">
            <p v-for="(entry, index) in liveLogs" :key="index" class="log-line" :class="logLevel(entry.text)">
              <span v-if="entry.time" class="log-time">{{ entry.time }}</span>
              <span class="log-text">{{ entry.text }}</span>
              <span v-if="entry.count > 1" class="log-repeat">（重复 {{ entry.count }} 次）</span>
            </p>
          </div>
          <p v-else-if="logsLoading" class="card-note" role="status">正在读取管理日志…</p>
          <div v-else-if="!logsError" class="empty">
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 6h16M4 12h16M4 18h9"/></svg>
            <p class="empty-title">暂无运行日志</p>
            <p class="card-note">管理服务暂未产生事件记录。</p>
          </div>
        </div>
      </section>
    </main>
  </div>

  <dialog ref="dialog" class="dialog-confirm" aria-labelledby="confirm-project-title" aria-describedby="confirm-project-description" @cancel="preventCancelDuringSave">
    <div class="modal-title" id="confirm-project-title">{{ existingWorkspace ? '确认已有工作区' : '确认新增工作区' }}</div>
    <div id="confirm-project-description">
      <p v-if="needsRenewal" class="modal-msg">将重新检查该目录的飞牛授权和读写权限。若目录已重建，保存后会更新工作区记录并停止正在运行的服务。</p>
      <p v-else class="modal-msg">{{ existingWorkspace ? '该目录已在授权列表中，无需重复添加。' : '该目录将加入授权列表，原有工作区与历史会话均会保留。若服务正在运行，保存后将自动停止，重启服务后全部工作区即可生效。' }}</p>
      <code class="project-path">{{ confirmedPath }}</code>
      <p class="modal-msg">任务涉及的项目内容会发送至 Kimi 模型；添加后可在 Kimi 工作台内切换工作区。</p>
    </div>
    <div v-if="dialogError" class="notice notice-danger" role="alert">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
      <span>{{ dialogError }}</span>
    </div>
    <div class="modal-actions">
      <form method="dialog"><button autofocus class="btn-outline" type="submit" :disabled="action === 'project'">取消</button></form>
      <button class="btn-primary" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="confirmProject">{{ action === 'project' ? '正在保存…' : existingWorkspace ? '确认' : '新增工作区' }}</button>
    </div>
  </dialog>

  <dialog ref="removalDialog" class="dialog-confirm" aria-labelledby="remove-project-title" aria-describedby="remove-project-description" @cancel="preventCancelDuringRemoval">
    <div class="modal-title" id="remove-project-title">确认移除工作区授权</div>
    <div id="remove-project-description">
      <p class="modal-msg">移除后，Kimi 将不再能访问此工作区；若服务正在运行，会先停止服务。此操作不会删除 NAS 上的目录或文件。</p>
      <code class="project-path">{{ removalPath }}</code>
    </div>
    <div v-if="removalError" class="notice notice-danger" role="alert">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
      <span>{{ removalError }}</span>
    </div>
    <div class="modal-actions">
      <form method="dialog"><button autofocus class="btn-outline" type="submit" :disabled="action === 'remove'">取消</button></form>
      <button class="btn-danger" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="confirmRemoval">{{ action === 'remove' ? '正在移除…' : '确认移除授权' }}</button>
    </div>
  </dialog>
</template>
