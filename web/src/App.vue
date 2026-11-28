<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import {
  ApiError, WORKSPACE_URL, claimOwner, errorMessage, getDevice, getLogs, getStatus, setProject, setService, startDevice,
  type DeviceStatus, type ServiceState, type Status,
} from './api'
import { authorizeProject, readProjectAuthorization } from './projectPicker'

type View = 'overview' | 'claim' | 'device' | 'project' | 'logs' | 'waiting' | 'unavailable'
type Action = 'claim' | 'device' | 'project' | 'start' | 'stop'

const steps = [
  { id: 'claim', label: '确认管理员' },
  { id: 'device', label: '登录 Kimi' },
  { id: 'project', label: '确认项目' },
] as const
const titles: Record<View, string> = {
  overview: '服务概览', claim: '确认当前管理员', device: '登录 Kimi', project: '确认项目目录',
  logs: '管理日志', waiting: '正在读取管理状态', unavailable: '无法读取管理状态',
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
const requestedView = ref<'overview' | 'device' | 'project' | 'logs'>(location.hash === '#logs' ? 'logs' : 'overview')
const heading = ref<HTMLHeadingElement>()
const serviceHeading = ref<HTMLHeadingElement>()
const dialog = ref<HTMLDialogElement>()
const pathInput = ref<HTMLInputElement>()
const codeElement = ref<HTMLElement>()
const projectPath = ref('')
const confirmedPath = ref('')
const pickedPaths = ref<string[]>([])
const projectError = ref('')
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
  if (!status.value) return -1
  if (!status.value.owner) return 0
  if (status.value.project) return -1
  return status.value.authenticated ? 2 : 1
})
const view = computed<View>(() => {
  if (!status.value) return statusError.value ? 'unavailable' : 'waiting'
  const step = activeStep.value
  return step === -1 ? requestedView.value : steps[step].id
})
const project = computed(() => status.value?.project ?? null)
const service = computed(() => status.value?.service)
const switchingProject = computed(() => !!project.value && project.value.path !== confirmedPath.value)
const serviceChanging = computed(() => service.value === 'starting' || service.value === 'stopping')
const canUseProject = computed(() => !!project.value?.authorized && !!project.value.writable)
const canOpen = computed(() => !action.value && !statusError.value && status.value?.authenticated && status.value.workspace_available && canUseProject.value && service.value === 'running')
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
  if (next === 'unavailable' && dialog.value?.open) dialog.value.close()
  if (next !== 'waiting') {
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

function confirmOwner(): void {
  void mutate('claim', claimOwner, '已确认应用所有者。')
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
      notice.value = '已选中用户码，请使用浏览器的复制功能。'
    }
  }
}

function editProject(): void {
  projectError.value = ''
  projectPath.value = project.value?.path ?? ''
  pickedPaths.value = []
  requestedView.value = 'project'
}

function pickProject(path?: string): void {
  projectError.value = ''
  try {
    authorizeProject(path)
  } catch {
    projectError.value = '无法打开飞牛目录授权。请在飞牛应用设置中授权目录，再手动输入绝对路径。'
  }
}

function reviewProject(): void {
  projectError.value = ''
  const path = projectPath.value
  if (!path.startsWith('/') || path.includes('\0') || path.split('/').includes('..')) {
    projectError.value = '请输入 NAS 上的绝对路径，例如 /vol1/1000/代码/家庭网站。路径不能包含上级目录（..）。'
    pathInput.value?.focus()
    return
  }
  confirmedPath.value = path
  dialogError.value = ''
  dialog.value?.showModal()
}

async function confirmProject(): Promise<void> {
  dialogError.value = ''
  const saved = await mutate('project', () => setProject(confirmedPath.value), '项目已保存。')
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
  if (!statusError.value) notice.value = '项目已保存。'
}

function preventCancelDuringSave(event: Event): void {
  if (action.value === 'project') event.preventDefault()
}

async function updateService(next: 'start' | 'stop', event: MouseEvent): Promise<void> {
  const trigger = event.currentTarget
  await mutate(next, () => setService(next), next === 'start' ? '已提交启动请求。' : '已提交停止请求。')
  await nextTick()
  if (view.value === 'overview' && (document.activeElement === trigger || document.activeElement === document.body)) {
    serviceHeading.value?.focus()
  }
}

function syncNavigation(): void {
  if (location.hash === '#logs') requestedView.value = 'logs'
  if (location.hash === '#overview' || !location.hash) requestedView.value = 'overview'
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
  <header class="masthead">
    <div class="masthead-inner">
      <span class="brand"><span class="brand-mark" aria-hidden="true"></span>Kimi Code</span>
      <span class="masthead-label">飞牛管理</span>
    </div>
  </header>

  <div class="layout">
    <aside class="rail" v-if="status" aria-label="应用管理">
      <template v-if="activeStep >= 0">
        <p class="rail-label">首次设置</p>
        <ol class="steps" aria-label="首次设置进度">
          <li v-for="(step, index) in steps" :key="step.id" :aria-current="activeStep === index ? 'step' : undefined" :class="{ completed: index < activeStep }">
            <span class="step-index" aria-hidden="true">{{ index < activeStep ? '✓' : index + 1 }}</span>
            <span>{{ step.label }}<span v-if="index < activeStep" class="sr-only">（已完成）</span></span>
          </li>
        </ol>
      </template>
      <nav v-else aria-label="管理页面">
        <a href="#overview" :aria-current="view === 'overview' ? 'page' : undefined" @click="requestedView = 'overview'">服务概览</a>
        <a href="#logs" :aria-current="view === 'logs' ? 'page' : undefined" @click="requestedView = 'logs'">管理日志</a>
      </nav>
    </aside>

    <main id="main" :class="{ 'full-width': !status }" tabindex="-1">
      <header class="page-header">
        <div>
          <h1 ref="heading" tabindex="-1">{{ pageTitle }}</h1>
          <p v-if="view === 'claim'">首位确认的飞牛管理员将成为 Kimi Code 的唯一所有者。</p>
          <p v-else-if="view === 'device'">使用 Kimi 账号授权这台 NAS。</p>
          <p v-else-if="view === 'project'">Kimi Code 在一个已授权的目录中读写项目。</p>
          <p v-else-if="view === 'logs'">查看管理服务记录的最近事件。</p>
        </div>
        <button v-if="view === 'overview'" class="button quiet" type="button" :disabled="!!action || statusLoading" @click="refreshStatus">刷新状态</button>
      </header>

      <div v-if="statusError" class="message error" role="alert">
        <p>{{ statusError }}</p>
        <button class="button" type="button" :disabled="statusLoading" @click="refreshStatus">{{ statusLoading ? '正在重试…' : '重试状态查询' }}</button>
      </div>
      <p v-if="actionError" class="message error" role="alert">{{ actionError }}</p>
      <p class="feedback" role="status" aria-live="polite" :class="{ 'sr-only': !notice }">{{ notice }}</p>

      <section v-if="view === 'claim'" class="section" aria-labelledby="admin-title">
        <h2 id="admin-title">当前飞牛账号</h2>
        <dl v-if="currentAdmin" class="details">
          <div><dt>管理员</dt><dd>{{ currentAdmin.username }}</dd></div>
          <div><dt>用户 ID</dt><dd><code>{{ currentAdmin.uid }}</code></dd></div>
        </dl>
        <p v-else class="muted">将绑定当前在飞牛网关登录的管理员账号。请先核对飞牛桌面上的账号。</p>
        <div class="actions">
          <button class="button primary" type="button" :disabled="!!action || !!statusError" @click="confirmOwner">{{ action === 'claim' ? '正在确认…' : '由我管理' }}</button>
        </div>
      </section>

      <section v-else-if="view === 'device'" class="section device" aria-labelledby="device-title">
        <h2 id="device-title">设备验证码</h2>
        <p v-if="deviceError" class="message error" role="alert">{{ deviceError }}</p>
        <p v-if="expired" class="message warning" role="status">验证码已过期。请获取新验证码。</p>
        <p v-else-if="device?.state === 'error'" class="message error" role="alert">{{ device.error }} 请重新获取验证码。</p>
        <template v-else-if="deviceCode && waitingForDevice">
          <p>打开验证地址，在 Kimi 页面输入下方用户码。也可以在手机上完成验证。</p>
          <a class="verification-url" :href="deviceCode.url" target="_blank" rel="noopener noreferrer">{{ deviceCode.url }} <span class="sr-only">（在新窗口打开）</span><span aria-hidden="true">↗</span></a>
          <div class="code-strip">
            <div><span class="field-label">用户码</span><code ref="codeElement" class="user-code">{{ deviceCode.userCode }}</code></div>
            <button class="button" type="button" @click="copyCode">复制用户码</button>
          </div>
          <p class="muted">等待 Kimi 确认授权<span v-if="expiresIn !== null">，剩余 {{ expirationLabel }}</span>。</p>
        </template>
        <p v-else-if="deviceLoading">正在查询设备登录状态…</p>
        <p v-else-if="waitingForDevice">设备授权正在进行，请稍候。</p>
        <p v-else-if="device?.state === 'authenticated'">Kimi 已返回授权结果，正在核对登录状态。</p>
        <p v-else>获取一次性验证码，按 Kimi 验证页面上的提示完成登录。</p>
        <div class="actions">
          <button v-if="!waitingForDevice && device?.state !== 'authenticated'" class="button primary" type="button" :disabled="!!action || !!statusError || deviceLoading" @click="requestDevice">
            {{ action === 'device' ? '正在获取…' : expired || device?.state === 'error' ? '获取新验证码' : '获取验证码' }}
          </button>
          <button class="button" type="button" :disabled="!!action || deviceLoading || statusLoading" @click="checkLogin">检查登录状态</button>
        </div>
      </section>

      <section v-else-if="view === 'project'" class="section" aria-labelledby="project-title">
        <h2 id="project-title">项目路径</h2>
        <form @submit.prevent="reviewProject">
          <div class="actions picker">
            <button class="button" type="button" :disabled="!!action || !!statusError" @click="pickProject()">从飞牛选择目录 <span aria-hidden="true">↗</span></button>
            <button v-if="project && !project.authorized" class="button" type="button" :disabled="!!action || !!statusError" @click="pickProject(project.path)">重新授权当前目录 <span aria-hidden="true">↗</span></button>
          </div>
          <div v-if="pickedPaths.length > 1" class="field">
            <label for="authorized-path">本次授权的目录</label>
            <select id="authorized-path" v-model="projectPath">
              <option v-for="path in pickedPaths" :key="path" :value="path">{{ path }}</option>
            </select>
          </div>
          <div class="field">
            <label for="project-path">NAS 绝对路径</label>
            <input id="project-path" ref="pathInput" v-model="projectPath" type="text" required autocomplete="off" spellcheck="false" autocapitalize="off" placeholder="/vol1/1000/代码/家庭网站" :aria-invalid="projectError ? 'true' : undefined" :aria-describedby="projectError ? 'path-help path-error' : 'path-help'" />
            <p id="path-help" class="muted">目录选择器不可用时，可以直接输入路径。请先在飞牛的应用设置中授予目录读写权限。</p>
            <p v-if="projectError" id="path-error" class="message error" role="alert">{{ projectError }}</p>
          </div>
          <p class="data-note">使用 Kimi 时，任务涉及的项目内容（如代码、文件内容和命令输出）会发送给 Kimi 模型。请确认该目录适合用于此用途。</p>
          <div class="actions">
            <button class="button primary" type="submit" :disabled="!!action || !!statusError || serviceChanging">核对项目</button>
            <button v-if="activeStep < 0" class="button" type="button" @click="requestedView = 'overview'">取消</button>
          </div>
          <p v-if="serviceChanging" class="muted" role="status">服务{{ serviceLabels[service!] }}，请等待状态更新后再保存项目。</p>
        </form>
      </section>

      <template v-else-if="view === 'overview' && status">
        <section class="section service" aria-labelledby="service-title">
          <div class="section-heading">
            <h2 id="service-title" ref="serviceHeading" tabindex="-1">Kimi 服务</h2>
            <span v-if="statusError" class="status neutral">状态待刷新</span>
            <span v-else class="status" :class="status.service" role="status"><span aria-hidden="true"></span>{{ serviceLabels[status.service] }}</span>
          </div>
          <p v-if="statusError">请重新查询服务状态。</p>
          <p v-else-if="!status.authenticated">请登录 Kimi 后继续使用工作台。</p>
          <p v-else-if="status.service === 'stopped' && canUseProject">启动服务后即可进入工作台。</p>
          <p v-else-if="status.service === 'starting' || status.service === 'stopping'">请等待管理服务确认状态。</p>
          <p v-else-if="status.service === 'running' && canUseProject && status.workspace_available">工作台已就绪。</p>
          <p v-else-if="!status.workspace_available" class="message warning">{{ status.workspace_message }}</p>
          <p v-else-if="status.service === 'error'">请查看最近错误或管理日志。若旧实例仍在运行，请先停止服务。</p>
          <p v-else>请检查当前项目的读写权限。</p>
          <div class="actions">
            <a v-if="canOpen" class="button primary" :href="WORKSPACE_URL">进入工作台 <span aria-hidden="true">↗</span></a>
            <button v-if="status.workspace_available && status.authenticated && (status.service === 'stopped' || status.service === 'error')" class="button primary" type="button" :disabled="!!action || !!statusError || !canUseProject" @click="updateService('start', $event)">
              {{ action === 'start' ? '正在提交…' : '启动服务' }}
            </button>
            <button v-if="status.service !== 'stopped'" class="button" type="button" :disabled="!!action || !!statusError || status.service === 'stopping'" @click="updateService('stop', $event)">
              {{ action === 'stop' ? '正在提交…' : '停止服务' }}
            </button>
          </div>
        </section>

        <section class="section" aria-labelledby="current-project-title">
          <div class="section-heading"><h2 id="current-project-title">当前项目</h2></div>
          <code v-if="project" class="project-path">{{ project.path }}</code>
          <p v-if="project?.authorized && project.writable" class="muted">已授权 · 可读写</p>
          <p v-else-if="project && !project.authorized" class="message warning">项目授权缺失。请重新授权当前目录，或切换到已授权目录。</p>
          <p v-else-if="project && !project.writable" class="message warning">当前项目为只读。请在飞牛应用设置中调整目录权限，再刷新状态。</p>
          <div class="actions inline-actions">
            <button class="button" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="editProject">切换项目</button>
            <button v-if="project && !project.authorized" class="button" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="pickProject(project.path)">重新授权</button>
          </div>
          <p v-if="projectError" class="message error" role="alert">{{ projectError }}</p>
        </section>

        <section class="section" aria-labelledby="instance-title">
          <h2 id="instance-title">应用信息</h2>
          <dl class="details">
            <div><dt>应用所有者</dt><dd>{{ status.owner?.username }}</dd></div>
            <div><dt>Kimi 账号</dt><dd>{{ statusError ? '状态待刷新' : status.authenticated ? '已登录' : '未登录' }}</dd></div>
            <div><dt>Kimi 版本</dt><dd><code>{{ status.kimi_version || '未报告' }}</code></dd></div>
          </dl>
          <div v-if="!status.authenticated" class="actions">
            <button class="button primary" type="button" :disabled="!!action || !!statusError" @click="requestedView = 'device'">重新登录 Kimi</button>
          </div>
          <div class="last-error">
            <h3>最近错误</h3>
            <p v-if="status.error" class="message warning">{{ status.error }}</p>
            <p v-else class="muted">{{ statusError ? '暂时无法查询。' : '暂无错误。' }}</p>
          </div>
        </section>
      </template>

      <section v-else-if="view === 'logs'" class="section" aria-labelledby="log-title">
        <div class="section-heading">
          <h2 id="log-title">最近日志</h2>
          <button class="button" type="button" :disabled="logsLoading" @click="refreshLogs">{{ logsLoading ? '读取中…' : '刷新日志' }}</button>
        </div>
        <p v-if="status?.error" class="message warning">{{ status.error }}</p>
        <p v-if="logsError" class="message error" role="alert">{{ logsError }}</p>
        <pre v-if="logs" tabindex="0" aria-label="最近日志内容">{{ logs }}</pre>
        <p v-else-if="!logsError" class="muted" role="status">{{ logsLoading ? '正在读取管理日志…' : '暂无日志。' }}</p>
      </section>
    </main>
  </div>

  <dialog ref="dialog" aria-labelledby="confirm-project-title" aria-describedby="confirm-project-description" @cancel="preventCancelDuringSave">
    <h2 id="confirm-project-title">{{ switchingProject ? '确认切换项目' : '确认使用此项目' }}</h2>
    <div id="confirm-project-description">
      <p v-if="switchingProject">当前项目的服务和任务会结束，之后可为新项目启动服务。</p>
      <p v-else>管理服务将检查目录的授权和读写权限。</p>
      <code class="project-path">{{ confirmedPath }}</code>
      <p>任务涉及的项目内容会发送给 Kimi 模型。</p>
    </div>
    <p v-if="dialogError" class="message error" role="alert">{{ dialogError }}</p>
    <div class="actions">
      <form method="dialog"><button autofocus class="button" type="submit" :disabled="action === 'project'">取消</button></form>
      <button class="button primary" type="button" :disabled="!!action || !!statusError || serviceChanging" @click="confirmProject">{{ action === 'project' ? '正在保存…' : switchingProject ? '结束当前任务并切换' : '确认项目' }}</button>
    </div>
  </dialog>
</template>
