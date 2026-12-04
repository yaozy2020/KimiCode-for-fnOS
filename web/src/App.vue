<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import {
  ApiError, WORKSPACE_URL, clearWorkspacePassword, errorMessage, generateWorkspacePassword, getDevice, getLogs,
  getStatus, removeProject, setProject, setService, setWorkspacePassword, startDevice,
  type DeviceStatus, type ServiceState, type Status,
} from './api'
import SectionNav from './views/SectionNav.vue'
import EnginesPanel from './views/EnginesPanel.vue'
import ProvidersPanel from './views/ProvidersPanel.vue'
import KimiIcon from './views/KimiIcon.vue'
import { authorizeProject, readProjectAuthorization } from './projectPicker'

type View = 'engines' | 'overview' | 'device' | 'project' | 'providers' | 'logs' | 'waiting' | 'unavailable'
type Action = 'device' | 'project' | 'remove' | 'auth' | 'start' | 'stop'
type EngineIntent = 'check' | 'manage'
type NavSection = 'overview' | 'configuration' | 'providers' | 'authorization' | 'logs'
type RequestedView = 'overview' | 'device' | 'project' | 'providers' | 'logs' | 'engines'

function viewFromHash(hash: string): RequestedView | null {
  if (hash === '#configuration') return 'engines'
  if (hash === '#providers') return 'providers'
  if (hash === '#authorization') return 'project'
  if (hash === '#logs') return 'logs'
  if (hash === '#overview') return 'overview'
  return null
}

const steps = [
  { id: 'project', label: '新增工作区' },
] as const
const titles: Record<View, string> = {
  engines: '服务版本', overview: '服务概览', device: '登录 Kimi', project: '项目授权', providers: '高级配置',
  logs: '管理日志', waiting: '正在加载管理状态', unavailable: '无法获取管理状态',
}
const serviceLabels: Record<ServiceState, string> = {
  stopped: '已停止', starting: '启动中', running: '运行中', stopping: '停止中', error: '运行异常',
}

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
const passwordInput = ref<HTMLInputElement>()
const codeElement = ref<HTMLElement>()
const passwordElement = ref<HTMLElement>()
const projectPath = ref('')
const confirmedPath = ref('')
const pickedPaths = ref<string[]>([])
const projectError = ref('')
const workspacePassword = ref('')
const generatedPassword = ref('')
const showPassword = ref(false)
const authError = ref('')
const dialogError = ref('')
const logs = ref<string | null>(null)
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

const activeStep = computed(() => {
  if (!status.value || status.value.projects.length > 0) return -1
  return 0
})
const view = computed<View>(() => {
  if (!status.value) return statusError.value ? 'unavailable' : 'waiting'
  const step = activeStep.value
  if (!status.value.engine_installed && !navigated.value) return 'engines'
  if (requestedView.value !== 'overview' || navigated.value) return requestedView.value
  return step === -1 ? requestedView.value : steps[step].id
})
const service = computed(() => status.value?.service)
const existingWorkspace = computed(() => !!status.value?.projects.some(project => project.path === confirmedPath.value))
const serviceChanging = computed(() => service.value === 'starting' || service.value === 'stopping')
const canUseProject = computed(() => !!status.value?.projects.length && status.value.projects.every(project => project.authorized && project.writable))
const canEditAuth = computed(() => !action.value && !statusError.value && service.value === 'stopped')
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
const pageTitle = computed(() => titles[view.value])
const serviceState = computed(() => {
  if (statusError.value) return ''
  const state = status.value?.service
  return state === 'running' ? 'running' : state === 'starting' || state === 'stopping' ? 'degraded' : 'stopped'
})

watch(view, async (next, previous) => {
  document.title = `${titles[next]} · Kimi Code`
  notice.value = ''
  actionError.value = ''
  if (next === 'device') void refreshDevice()
  if (next === 'logs') void refreshLogs()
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
      if (fresh.authenticated && requestedView.value === 'device') requestedView.value = 'overview'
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
  if (logsLoading.value) return
  logsLoading.value = true
  logsError.value = ''
  try {
    logs.value = await getLogs()
  } catch (error) {
    logsError.value = errorMessage(error)
    if (error instanceof ApiError && (error.status === 401 || error.status === 403)) {
      logs.value = null
      await refreshStatus()
    }
  } finally {
    logsLoading.value = false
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

async function updateWorkspaceAuth(generate: boolean): Promise<void> {
  authError.value = ''
  const length = Array.from(workspacePassword.value).length
  if (!generate && (length < 8 || length > 128 || !/^[\x20-\x7E]+$/.test(workspacePassword.value))) {
    authError.value = '访问密码须为 8 到 128 个字符，只能包含可见 ASCII 字符和空格。'
    passwordInput.value?.focus()
    return
  }
  const saved = await mutate('auth', async () => {
    if (generate) {
      generatedPassword.value = await generateWorkspacePassword()
    } else {
      await setWorkspacePassword(workspacePassword.value)
      generatedPassword.value = ''
    }
  }, generate ? '已生成新密码。请复制保存，再启动服务。' : '访问密码已保存，重启服务后生效。')
  if (saved && !generate) workspacePassword.value = ''
}

async function removeWorkspacePassword(): Promise<void> {
  authError.value = ''
  const removed = await mutate('auth', clearWorkspacePassword, '访问密码已移除，下次启动将使用临时内部令牌。')
  if (removed) generatedPassword.value = ''
}

async function copySecret(value: string, element: HTMLElement | undefined, label: string): Promise<void> {
  if (!value) return
  try {
    await navigator.clipboard.writeText(value)
    notice.value = `已复制${label}。`
  } catch {
    const selection = getSelection()
    if (!selection || !element) return
    const range = document.createRange()
    range.selectNodeContents(element)
    selection.removeAllRanges()
    selection.addRange(range)
    // The legacy copy command can work when fnOS is opened over plain HTTP.
    if (document.execCommand('copy')) {
      selection.removeAllRanges()
      notice.value = `已复制${label}。`
    } else {
      notice.value = `已选中${label}，请使用浏览器快捷方式复制。`
    }
  }
}

async function copyCode(): Promise<void> {
  const code = deviceCode.value?.userCode
  if (!code || expired.value) return
  await copySecret(code, codeElement.value, '用户码')
}

async function copyGeneratedPassword(): Promise<void> {
  await copySecret(generatedPassword.value, passwordElement.value, '访问密码')
}

function editProject(): void {
  projectError.value = ''
  projectPath.value = ''
  pickedPaths.value = []
  navigated.value = true
  requestedView.value = 'project'
}

function openEngines(intent: EngineIntent = 'manage'): void {
  engineIntent.value = intent
  navigated.value = true
  requestedView.value = 'engines'
}

function navigateSection(id: NavSection): void {
  if (id === 'authorization') {
    editProject()
    return
  }
  if (id === 'configuration') {
    openEngines('manage')
    return
  }
  navigated.value = true
  requestedView.value = id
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
  requestedView.value = 'overview'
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

async function updateService(next: 'start' | 'stop', event: MouseEvent): Promise<void> {
  const trigger = event.currentTarget
  await mutate(next, () => setService(next), next === 'start' ? '已发送服务启动指令。' : '已发送服务停止指令。')
  await nextTick()
  if (view.value === 'overview' && (document.activeElement === trigger || document.activeElement === document.body)) {
    serviceHeading.value?.focus()
  }
}

function syncNavigation(): void {
  if (location.hash === '#configuration') openEngines('manage')
  else if (location.hash === '#providers') { navigated.value = true; requestedView.value = 'providers' }
  else if (location.hash === '#authorization') editProject()
  else if (location.hash === '#logs') { navigated.value = true; requestedView.value = 'logs' }
  else if (location.hash === '#overview' || !location.hash) {
    if (location.hash === '#overview') navigated.value = true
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
  const result = readProjectAuthorization()
  if (result) {
    navigated.value = true
    requestedView.value = 'project'
    pickedPaths.value = result.paths
    projectPath.value = result.paths[0] ?? ''
    projectError.value = result.error
  }
  await refreshStatus()
  timer = window.setInterval(tick, 1_000)
  window.addEventListener('focus', tick)
  window.addEventListener('hashchange', syncNavigation)
})

onUnmounted(() => {
  window.clearInterval(timer)
  window.removeEventListener('focus', tick)
  window.removeEventListener('hashchange', syncNavigation)
})
</script>

<template>
  <a class="skip" href="#main">跳到主要内容</a>
  <div id="consoleRoot">
    <SectionNav :active="view === 'engines' ? 'configuration' : view === 'project' ? 'authorization' : view" @navigate="navigateSection" />

    <main id="main" class="main-content" tabindex="-1">
      <header class="page-header">
        <div>
          <div class="page-brand"><span class="page-brand-icon" aria-hidden="true"><KimiIcon :size="30" /></span>Kimi Code</div>
          <h1 ref="heading" tabindex="-1">{{ pageTitle }}</h1>
          <p v-if="view === 'engines'">从官方源在线获取引擎版本，本地校验通过后即可切换使用。</p>
          <p v-else-if="view === 'device'">使用 Kimi 账号登录并授权此 NAS 设备。</p>
          <p v-else-if="view === 'project'">仅已授权的目录可供 Kimi 读取和修改项目文件。</p>
          <p v-else-if="view === 'providers'">管理自定义模型供应商、思考档位与工具能力。</p>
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

      <EnginesPanel v-if="view === 'engines'" :stopped="service === 'stopped' || service === 'error'" :autostart="engineIntent === 'check'" @changed="refreshStatus" />
      <ProvidersPanel v-else-if="view === 'providers' && status" :engine-installed="status.engine_installed" :engine-selected="Boolean(status.kimi_version)" />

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
            <p class="card-note">在电脑或手机浏览器中打开下方验证地址，并输入用户码完成授权。</p>
            <a class="verification-url" :href="deviceCode.url" target="_blank" rel="noopener noreferrer">{{ deviceCode.url }} <span class="sr-only">（在新窗口打开）</span></a>
            <div class="code-strip">
              <div><span class="field-label">用户码</span><code ref="codeElement" class="user-code">{{ deviceCode.userCode }}</code></div>
              <button class="btn-outline btn-sm" type="button" @click="copyCode">复制用户码</button>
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
          <div class="section-label">已授权工作区</div>
          <div v-for="item in status.projects" :key="item.path" class="info-row">
            <code>{{ item.path }}</code>
            <span class="info-val is-text" :class="{ 'is-muted': !item.authorized || !item.writable }">{{ item.authorized && item.writable ? '可读写' : '需重新授权' }}</span>
            <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="reviewRemoval(item.path)">移除授权</button>
          </div>
          <p class="card-note">此处仅管理目录授权，新增目录不会影响已有工作区；移除授权不会删除目录或文件。进入 Kimi 工作台后可自由切换。</p>
        </div>
        <form class="card-body" @submit.prevent="reviewProject">
          <div class="actions">
            <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="pickProject()">从飞牛选择目录</button>
            <template v-for="item in status?.projects.filter(item => !item.authorized || !item.writable)" :key="item.path">
              <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="pickProject(item.path)">重新授权 {{ item.path }}</button>
            </template>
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
            <button v-if="activeStep < 0" class="btn-outline btn-sm" type="button" @click="requestedView = 'overview'">取消</button>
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
            <p v-else-if="status.service === 'stopped' && canUseProject" class="card-note">启动后即可进入工作台，无需重复登录。</p>
            <p v-else-if="status.service === 'starting' || status.service === 'stopping'" class="card-note">服务状态切换中，请稍候…</p>
            <p v-else-if="status.service === 'running' && canUseProject && status.workspace_available" class="card-note">服务运行正常，可随时进入工作台。</p>
            <div v-else-if="!status.workspace_available" class="notice notice-warn">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
              <span>{{ status.workspace_message }}</span>
            </div>
            <p v-else-if="status.service === 'error'" class="card-note">服务运行异常，请前往“管理日志”排查；若旧实例仍在运行，请先点击“停止服务”。</p>
            <p v-else class="card-note">部分工作区缺少读写权限或授权已失效，请前往“项目授权”检查。</p>
          </div>
          <div class="card-actions">
            <a v-if="canOpen" class="btn btn-primary btn-sm" :href="WORKSPACE_URL">进入工作台</a>
            <button v-if="status.workspace_available && (status.service === 'stopped' || status.service === 'error')" class="btn-primary btn-sm" type="button" :disabled="!!action || !!statusError || !canUseProject" @click="updateService('start', $event)">
              {{ action === 'start' ? '启动中…' : '启动服务' }}
            </button>
            <button v-if="status.service !== 'stopped'" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError || status.service === 'stopping'" @click="updateService('stop', $event)">
              {{ action === 'stop' ? '停止中…' : '停止服务' }}
            </button>
          </div>
        </section>

        <section class="card workspace-auth" aria-labelledby="workspace-auth-title">
          <div class="card-title">
            <h2 class="card-title-left" id="workspace-auth-title">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="4" y="10" width="16" height="11" rx="2"/><path d="M8 10V7a4 4 0 0 1 8 0v3"/></svg>
              工作台访问密码
            </h2>
            <span class="status-head" :data-state="status.workspace_password_configured ? 'running' : 'stopped'">{{ status.workspace_password_configured ? '已设置' : '未设置' }}</span>
          </div>
          <form class="card-body" action="#overview" method="post" aria-labelledby="workspace-auth-title" @submit.prevent="updateWorkspaceAuth(false)">
            <p class="card-note">密码用于原生工作台登录框，飞牛管理员身份校验始终保留。</p>
            <div class="field">
              <label class="field-label" for="workspace-password">自定义访问密码</label>
              <input id="workspace-password" ref="passwordInput" v-model="workspacePassword" name="workspace_password" :type="showPassword ? 'text' : 'password'" required minlength="8" maxlength="128" autocomplete="new-password" autocapitalize="off" spellcheck="false" aria-describedby="workspace-password-help" :aria-invalid="authError ? 'true' : undefined" @input="authError = ''" />
              <p id="workspace-password-help" class="card-note">8–128 个字符，仅限可见 ASCII 字符和空格；保存后重启服务生效。</p>
            </div>
            <div v-if="authError" class="notice notice-danger" role="alert"><span>{{ authError }}</span></div>
            <div class="card-actions">
              <button class="btn-primary btn-sm" type="submit" :disabled="!canEditAuth">{{ action === 'auth' ? '正在保存…' : '保存自定义密码' }}</button>
              <button class="btn-outline btn-sm" type="button" :disabled="!canEditAuth" @click="updateWorkspaceAuth(true)">自动生成密码</button>
              <button class="btn-outline btn-sm" type="button" :aria-pressed="showPassword" @click="showPassword = !showPassword">{{ showPassword ? '隐藏输入' : '显示输入' }}</button>
              <button v-if="status.workspace_password_configured" class="btn-outline btn-sm" type="button" :disabled="!canEditAuth" @click="removeWorkspacePassword">移除密码</button>
            </div>
            <p v-if="service !== 'stopped'" class="card-note" role="status">请先停止服务，再修改访问密码。</p>
            <div v-if="generatedPassword" class="code-strip generated-password">
              <div><span class="field-label">新生成的访问密码（仅此一次显示）</span><code ref="passwordElement" class="user-code">{{ generatedPassword }}</code></div>
              <button class="btn-outline btn-sm" type="button" @click="copyGeneratedPassword">复制访问密码</button>
            </div>
          </form>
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
            <div v-if="!status.engine_installed" class="notice notice-info">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 3 4 7.5v9L12 21l8-4.5v-9Z"/><path d="m4 7.5 8 4.5 8-4.5"/><path d="M12 12v9"/></svg>
              <span>支持在线获取官方引擎，本地校验完整性后即可启用。</span>
            </div>
          </div>
          <div class="card-actions">
            <button type="button" class="btn-primary btn-sm" :disabled="!!action || !!statusError" @click="openEngines('check')">检查官方更新</button>
          </div>
        </section>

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
            <div class="actions">
              <button v-if="!status.authenticated" class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="requestedView = 'device'">账号登录（可选）</button>
              <button class="btn-outline btn-sm" type="button" :disabled="!!action || !!statusError" @click="requestedView = 'providers'">自定义供应商</button>
            </div>
            <p class="section-label">最近错误</p>
            <div v-if="status.error" class="notice notice-warn">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
              <span>{{ status.error }}</span>
            </div>
            <p v-else class="card-note">{{ statusError ? '暂时无法查询。' : '暂无异常记录。' }}</p>
          </div>
        </section>
      </div>

      <section v-else-if="view === 'logs'" class="card" aria-labelledby="log-title">
        <div class="card-title">
          <h2 class="card-title-left" id="log-title">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><rect x="4" y="3" width="16" height="18" rx="2"/><path d="M8 8h8M8 12h8m-8 4h5"/></svg>
            最近日志
          </h2>
          <button class="btn-outline btn-xs" type="button" :disabled="logsLoading" @click="refreshLogs">{{ logsLoading ? '读取中…' : '刷新日志' }}</button>
        </div>
        <div class="card-body">
          <div v-if="status?.error" class="notice notice-warn">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
            <span>{{ status.error }}</span>
          </div>
          <div v-if="logsError" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <span>{{ logsError }}</span>
          </div>
          <pre v-if="logs" tabindex="0" aria-label="最近日志内容">{{ logs }}</pre>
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
      <p class="modal-msg">{{ existingWorkspace ? '该目录已在授权列表中，无需重复添加。' : '该目录将加入授权列表，原有工作区与历史会话均会保留。若服务正在运行，保存后将自动停止，重启服务后全部工作区即可生效。' }}</p>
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
