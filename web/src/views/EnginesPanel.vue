<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import KimiIcon from './KimiIcon.vue'
import { authorizedFetch, type ServiceState } from '../api'

const PAGE_SIZE = 10
const catalogAction = `${import.meta.env.BASE_URL}api/engines/catalog`
const props = defineProps<{ service?: ServiceState; hasProjects: boolean; autostart?: boolean }>()
const stopped = computed(() => props.service === 'stopped' || props.service === 'error')
const emit = defineEmits<{ changed: [] }>()
interface Release { id: string; version: string; source?: string; runtime?: string; adaptation?: string; download_source?: string; installed?: boolean }
class WorktreeImpact extends Error {
  readonly count: number
  constructor(message: string, count: number) { super(message); this.count = count }
}
class EngineAdaptationFailure extends Error {}
interface SwitchTarget { id: string; from?: string; impact?: WorktreeImpact }
const switchDialog = ref<HTMLDialogElement | null>(null)
const pendingSwitch = ref<SwitchTarget | null>(null)
const list = ref<HTMLUListElement | null>(null)
function supportsWorktree(row: Release) {
  return row.runtime === 'node' && row.adaptation === 'fnos-worktree-v1'
}
interface Tool { id: string; name: string; available: boolean; path: string | null; version: string | null; reason: string | null }
interface Environment { host: Tool[]; sandbox: Tool[] | null; sandbox_status: string; node_installer: { available: boolean; path: string | null; version: string | null; reason: string | null } }
const environment = ref<Environment | null>(null), environmentBusy = ref(false), environmentError = ref('')
const reasonNames: Record<string, string> = { missing: '未安装或未找到', permission: '无执行权限', probe_failed: '版本探测失败', node_missing: '未找到 Node.js', node_permission: '包账号无执行权限', node_version: '版本低于 24.16', node_probe_failed: '版本探测失败' }
async function probeEnvironment() {
  if (environmentBusy.value) return
  environmentBusy.value = true; environmentError.value = ''
  try { environment.value = await call('/environment') }
  catch (reason) { environmentError.value = reason instanceof Error ? reason.message : '环境探测失败' }
  finally { environmentBusy.value = false }
}
function sandboxTool(id: string) { return environment.value?.sandbox?.find(tool => tool.id === id) }
function toolState(tool: Tool | undefined) { return tool?.available ? `${tool.version} · ${tool.path}` : reasonNames[tool?.reason || ''] || '未验证' }
const runtime = ref<'node' | 'native'>('node')
const npmSource = ref<'npmjs' | 'npmmirror'>('npmjs')
const downloadSource = computed(() => runtime.value === 'native' ? 'official' : npmSource.value)
const sourceNames: Record<string, string> = { npmjs: 'npm 官方仓库', npmmirror: 'npmmirror 国内镜像', official: 'Kimi 官方制品' }
function installLabel(row: Release) {
  const method = row.runtime === 'node' ? 'npm / Node.js' : row.runtime === 'native' ? '原生二进制' : '旧版安装'
  return `${method} · ${sourceNames[row.download_source || ''] || '未记录下载源'}`
}
function changeRuntime() {
  void run('正在加载版本列表…', async () => {
    available.value = []
    adaptationErrors.value = {}
    notice.value = '安装方式已更改，请点击“检查官方更新”获取对应版本。'
  })
}
interface Row extends Release { installed: boolean }
const items = ref<Release[]>([]), available = ref<Release[]>([])
const current = ref(''), page = ref(0)
const loaded = ref(false)
const busy = ref(false), stage = ref(''), error = ref(''), notice = ref('')
const adaptationErrors = ref<Record<string, string>>({})
const versionOrder = new Intl.Collator('en', { numeric: true })
const releases = computed(() => {
  const byId = new Map<string, Row>()
  for (const item of available.value) byId.set(item.id, { ...item, installed: false })
  for (const item of items.value) byId.set(item.id, { ...item, installed: true })
  return [...byId.values()].sort((a, b) => versionOrder.compare(b.version, a.version)
    || Number(b.installed) - Number(a.installed) || a.id.localeCompare(b.id))
})
const totalRows = computed(() => releases.value.length)
const pageCount = computed(() => Math.max(1, Math.ceil(totalRows.value / PAGE_SIZE)))
const rows = computed(() => releases.value.slice(page.value * PAGE_SIZE, (page.value + 1) * PAGE_SIZE))
const currentOnPage = computed(() => rows.value.some(item => item.id === current.value))
const firstActivation = computed(() => stopped.value && !current.value && items.value.length === 1)
const canChoose = computed(() => !busy.value && (stopped.value || (props.service === 'running' && !!current.value)))
const feedback = computed(() => error.value || (busy.value ? stage.value : notice.value))
watch(feedback, (message, _, onCleanup) => {
  if (message && !busy.value && !error.value) {
    const timer = window.setTimeout(() => { notice.value = '' }, Math.max(5000, message.length * 160))
    onCleanup(() => window.clearTimeout(timer))
  }
})

async function call(path = '', body?: BodyInit) {
  const response = await authorizedFetch(`${import.meta.env.BASE_URL}api/engines${path}`, {
    method: body === undefined ? 'GET' : 'POST', body, cache: 'no-store', mode: 'same-origin',
    headers: typeof body === 'string' ? {'Content-Type':'application/json'} : {},
  })
  if (!response.ok) {
    const data = await response.json().catch(() => ({}))
    if (path === '/select' && response.status === 409 && data.code === 'worktree_confirmation_required'
        && Number.isSafeInteger(data.affected_sessions) && data.affected_sessions > 0) {
      throw new WorktreeImpact(data.error, data.affected_sessions)
    }
    if (path === '/download' && typeof data.error === 'string' && data.error.includes('[adaptation_unsupported]')) {
      throw new EngineAdaptationFailure(data.error)
    }
    throw new Error(data.error || data.message || `管理请求失败（${response.status}）`)
  }
  return response.status === 204 ? null : response.json()
}

async function refresh(target = page.value): Promise<void> {
  const data = await call(`?offset=0&limit=${PAGE_SIZE}`)
  const installed: Release[] = [...data.items]
  for (let offset = PAGE_SIZE; offset < data.total; offset += PAGE_SIZE) {
    const next = await call(`?offset=${offset}&limit=${PAGE_SIZE}`)
    if (next.total !== data.total || next.current !== data.current || !next.items.length) {
      throw new Error('版本列表已变更，请刷新后再试。')
    }
    installed.push(...next.items)
  }
  items.value = installed
  current.value = data.current || ''
  page.value = Math.min(target, pageCount.value - 1)
  loaded.value = true
}

async function run(stageText: string, fn: () => Promise<void>, refreshAfter = true) {
  if (busy.value) return
  busy.value = true; stage.value = stageText; notice.value = ''; error.value = ''
  try {
    await fn()
    if (refreshAfter) await refresh()
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : '操作失败'
  } finally {
    busy.value = false; stage.value = ''
  }
}

function reload() { void run('正在加载版本列表…', async () => {}) }
function check() {
  void run('正在获取官方版本目录…', async () => {
    adaptationErrors.value = {}
    try {
      const data = await call(`/catalog?offset=0&limit=10&runtime=${runtime.value}`)
      available.value = data.items
      page.value = 0
    } catch {
      // 官方目录不可用时仍展示本地版本，保留离线管理入口。
      await refresh()
      throw new Error('暂时无法获取官方版本目录，请检查网络后重试。')
    }
    notice.value = '已获取最新官方版本列表。'
  })
}
const pendingDownload = ref<string | null>(null)
const cancellingDownload = ref(false)
let cancelRequested = false
function download(id: string) {
  pendingDownload.value = id
  delete adaptationErrors.value[id]
  void run(`正在下载并校验版本 ${id}…`, async () => {
    try {
      const installed: Release = await call('/download', JSON.stringify({id, download_source: downloadSource.value}))
      if (cancelRequested) return
      if (installed.id !== id) available.value = available.value.filter(item => item.id !== id)
      emit('changed')
      if (installed.id === `${id}-basic`) {
        notice.value = `${installed.version} 的 Worktree 适配暂不可用，已安装基础模式。启用前将预检普通会话。后续可重新检查并下载完整适配版。`
      } else {
        notice.value = current.value ? '版本已下载并校验完成，可点击「切换到此版本」。' : '版本已下载并校验完成，请点击「启用此版本」继续。'
      }
    } catch (reason) {
      if (reason instanceof EngineAdaptationFailure && !cancelRequested) {
        adaptationErrors.value[id] = reason.message
      } else if (!cancelRequested) throw reason
    } finally {
      pendingDownload.value = null
      cancelRequested = false
    }
  })
}
async function cancelDownload() {
  const id = pendingDownload.value
  if (!id || cancellingDownload.value) return
  cancelRequested = true
  cancellingDownload.value = true
  notice.value = ''; error.value = ''
  try {
    await call('/cancel', JSON.stringify({ id }))
    emit('changed')
    notice.value = `已取消下载 ${id}：安装器已停止，临时目录已清理；已安装版本不受影响。`
  } catch (reason) {
    cancelRequested = false
    error.value = reason instanceof Error ? reason.message : '取消下载失败'
  } finally {
    cancellingDownload.value = false
  }
}
async function askSwitch(target: SwitchTarget) {
  pendingSwitch.value = target
  await nextTick()
  switchDialog.value?.showModal()
}
function choose(id: string) {
  if (!canChoose.value || id === current.value) return
  if (props.service === 'running') void askSwitch({ id, from: current.value })
  else submitSwitch({ id })
}
function confirmSwitch() {
  const target = pendingSwitch.value
  switchDialog.value?.close()
  if (target) submitSwitch(target)
}
function submitSwitch({ id, from, impact }: SwitchTarget) {
  const progress = from ? `正在停止服务、预检 ${id} 并重新启动…` : `正在预检并启用 ${id}…`
  void run(progress, async () => {
    try {
      await call('/select', JSON.stringify({ id, restart_from: from, confirm_worktree_loss: impact?.count }))
    } catch (reason) {
      // A failed restart can still leave a new version selected. Reconcile both views.
      await refresh().catch(() => { loaded.value = false })
      if (!(reason instanceof WorktreeImpact) || !loaded.value) throw reason
      await askSwitch({ id, from, impact: reason })
      return
    } finally {
      emit('changed')
    }
    notice.value = from ? `已切换至 ${id}，服务已通过自检并启动。`
      : rows.value.some(row => row.id === id && row.runtime === 'native') ? '原生版已启用。请在概览开启内网访问，完成项目授权后启动服务。'
      : props.hasProjects ? '版本已启用。服务保持停止，可在概览中启动。' : '版本已启用。完成项目授权并启动服务后，即可打开工作台。'
    try { await refresh() }
    catch { throw new Error(`${notice.value} 列表刷新失败，请重试。`) }
  }, false)
}
const pendingRemove = ref<string | null>(null)
function askRemove(id: string) {
  pendingRemove.value = pendingRemove.value === id ? null : id
}
function remove(id: string) {
  void run(`正在删除版本 ${id}…`, async () => {
    await call('/remove', JSON.stringify({ id }))
    pendingRemove.value = null
    emit('changed')
    notice.value = `已删除版本 ${id}：只移除了引擎目录，账号、会话与项目数据保留。`
  })
}
async function goPage(target: number) {
  if (target < 0 || target >= pageCount.value) return
  page.value = target
  pendingRemove.value = null
  notice.value = ''
  await nextTick()
  list.value?.focus({ preventScroll: true })
  list.value?.scrollIntoView({ block: 'start' })
}
onMounted(() => {
  void probeEnvironment()
  if (props.autostart) check()
  else void reload()
})
</script>

<template>
  <section class="card engine-panel" aria-labelledby="engine-panel-title">
    <div class="card-title">
      <h2 class="card-title-left" id="engine-panel-title">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4.5 16.5c-1.5 1.26-2 5-2 5s3.74-.5 5-2c.71-.84.7-2.13-.09-2.91a2.18 2.18 0 0 0-2.91-.09zM12 15l-3-3a22 22 0 0 1 2-3.95A12.88 12.88 0 0 1 22 2c0 2.72-.78 7.5-6 11a22.35 22.35 0 0 1-4 2z"/></svg>
        服务版本
      </h2>
      <div class="card-title-actions">
        <button class="btn-outline btn-xs" type="button" :disabled="busy" @click="reload">刷新</button>
      </div>
    </div>
    <div class="card-body">
      <p class="card-note">官方稳定版下载后会在本机校验。启用前会在临时副本中预检普通会话和手动审批。</p>
      <details class="runtime-environment">
        <summary>本机环境 <span v-if="environment?.node_installer.available">· Node.js {{ environment.node_installer.version }}</span><span v-else-if="environmentBusy">· 探测中…</span></summary>
        <p class="card-note">复用系统和飞牛已安装工具，不额外安装运行时。项目工具以沙箱内实测结果为准。</p>
        <button class="btn-outline btn-xs" type="button" :disabled="environmentBusy" @click="probeEnvironment">{{ environmentBusy ? '正在探测…' : '重新探测' }}</button>
        <p v-if="environmentError" class="card-note" role="alert">{{ environmentError }}</p>
        <template v-if="environment">
          <p class="card-note">服务安装使用：{{ environment.node_installer.available ? `${environment.node_installer.version} · ${environment.node_installer.path}` : reasonNames[environment.node_installer.reason || ''] || '未找到可用 Node.js' }}</p>
          <p v-if="environment.sandbox_status !== 'verified'" class="card-note" role="status">项目沙箱探测未通过，暂不能确认工具在项目中可用。</p>
          <dl class="runtime-tools">
            <div v-for="tool in environment.host" :key="tool.id">
              <dt>{{ tool.name }}</dt>
              <dd>后台：{{ toolState(tool) }}</dd>
              <dd>项目：{{ toolState(sandboxTool(tool.id)) }}</dd>
            </div>
          </dl>
        </template>
      </details>
      <form class="engine-install-options" :action="catalogAction" method="get" aria-label="版本安装选项" @submit.prevent="check">
        <div class="field">
          <label class="field-label" for="engine-runtime">安装方式</label>
          <select id="engine-runtime" v-model="runtime" name="runtime" :disabled="busy" aria-describedby="engine-install-help" @change="changeRuntime">
            <option value="node">npm 包 / Node.js（推荐）</option>
            <option value="native">原生二进制</option>
          </select>
        </div>
        <div class="field">
          <label class="field-label" for="engine-download-source">下载源</label>
          <select v-if="runtime === 'node'" id="engine-download-source" v-model="npmSource" name="download_source" :disabled="busy" aria-describedby="engine-install-help">
            <option value="npmjs">npm 官方仓库</option>
            <option value="npmmirror">npmmirror 国内镜像</option>
          </select>
          <select v-else id="engine-download-source" name="download_source" disabled aria-describedby="engine-install-help">
            <option value="official">Kimi 官方制品</option>
          </select>
        </div>
        <button class="btn-sm" :class="firstActivation ? 'btn-outline' : 'btn-primary'" type="submit" :disabled="busy">检查官方更新</button>
      </form>
      <p id="engine-install-help" class="card-note" role="status">{{ runtime === 'node' ? 'npm 提供完整飞牛适配，需要 Node.js 24.16+。Worktree 支持以版本标记为准。国内镜像只提供包下载，校验摘要仍从 npm 官方仓库获取；切换下载源不会更改已安装的版本。' : '原生二进制仅通过「概览」中的独立反代打开自带 Web，不保证兼容。此安装方式暂不支持 Worktree 和 NAS 文件选择。2.10.1 原生版未通过隔离检查，请选 npm。' }}</p>
      <template v-if="!loaded && !error">
        <div v-if="busy" class="busy-state">
          <span class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
          <p class="card-note" role="status">{{ stage }}</p>
        </div>
        <p v-else class="card-note" role="status">正在加载版本列表…</p>
      </template>
      <template v-else-if="!loaded">
        <div class="notice notice-danger" role="alert">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
          <span>{{ error }}</span>
        </div>
        <div class="actions"><button class="btn-outline btn-sm" type="button" :disabled="busy" @click="reload">重新加载</button></div>
      </template>
      <template v-else>
        <div v-if="!rows.length" class="empty">
          <KimiIcon :size="34" />
          <p class="empty-title">尚未下载版本</p>
          <p class="card-note">使用上方“检查官方更新”，在此查看并选择官方稳定版本。</p>
        </div>
        <template v-else>
          <p v-if="current && !currentOnPage" class="card-note">当前正在使用 {{ current }}（位于其他分页）。</p>
          <ul ref="list" class="engine-list" tabindex="-1" aria-label="服务版本列表">
            <li v-for="row in rows" :key="row.id" class="engine-row" :class="{ 'is-current': row.id === current }">
              <div class="engine-row-info">
                <div class="engine-heading">
                  <span class="engine-version">{{ row.id }}</span>
                  <span v-if="row.installed" class="engine-tags" :class="{ 'is-active': row.id === current }">{{ row.id === current ? '使用中' : '已安装' }}</span>
                </div>
                <span v-if="row.installed" class="release-meta"><span>{{ installLabel(row) }}</span> · <span>{{ row.runtime === 'native' ? '仅反代 · 不保证兼容' : supportsWorktree(row) ? '已适配 Worktree' : '基础模式 · 无 Worktree' }}</span></span>
                <span v-else-if="row.source === 'official'" class="release-meta">{{ row.runtime === 'native' ? '原生二进制' : 'npm / Node.js' }} · {{ sourceNames[downloadSource] }}</span>
              </div>
              <button v-if="!row.installed" class="btn-outline btn-sm" type="button" :disabled="busy" :aria-label="`下载 ${row.id}`" :aria-describedby="adaptationErrors[row.id] ? `engine-download-error-${row.id}` : undefined" @click="download(row.id)">下载</button>
              <div v-else-if="row.id !== current" class="engine-actions">
                <button class="btn-sm" :class="firstActivation ? 'btn-primary' : 'btn-outline'" type="button" :disabled="!canChoose" :aria-haspopup="service === 'running' ? 'dialog' : undefined" @click="choose(row.id)">{{ current ? '切换到此版本' : '启用此版本' }}</button>
                <button class="btn-outline btn-sm" type="button" :disabled="busy" @click="pendingRemove === row.id ? remove(row.id) : askRemove(row.id)">{{ pendingRemove === row.id ? '确认删除' : '删除' }}</button>
              </div>
              <p v-if="adaptationErrors[row.id]" class="engine-row-error" role="alert" :id="`engine-download-error-${row.id}`">{{ adaptationErrors[row.id] }}</p>
              <div v-if="pendingDownload === row.id" class="engine-download-progress">
                <div class="engine-download-heading">
                  <span class="card-note" role="status">{{ cancellingDownload ? `正在取消下载 ${row.id}…` : `正在下载并校验 ${row.id}…` }}</span>
                  <button class="btn-outline btn-sm" type="button" :disabled="cancellingDownload" @click="cancelDownload">{{ cancellingDownload ? '正在取消…' : '取消下载' }}</button>
                </div>
                <span class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
              </div>
            </li>
          </ul>
          <nav v-if="totalRows > PAGE_SIZE" class="engine-pagination" aria-label="版本分页">
            <button class="btn-outline btn-sm" type="button" :disabled="busy || page === 0" @click="goPage(page - 1)">上一页</button>
            <span class="engine-page-label" role="status">第 {{ page + 1 }} / {{ pageCount }} 页 · 共 {{ totalRows }} 个版本</span>
            <button class="btn-outline btn-sm" type="button" :disabled="busy || page >= pageCount - 1" @click="goPage(page + 1)">下一页</button>
          </nav>
          <p class="card-note">各版本共享账号、设置、会话和工作区文件。预检失败时保留原版本。</p>
        </template>
      </template>
    </div>
    <Teleport to="body">
      <div v-if="loaded && feedback && (!pendingDownload || error)" class="engine-feedback" :class="{ 'is-error': error }">
        <div class="busy-state">
          <span v-if="error" role="alert">{{ error }}</span>
          <span v-else role="status" aria-live="polite" aria-atomic="true">{{ feedback }}</span>
          <span v-if="busy && !error" class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
        </div>
        <button v-if="!busy || error" type="button" class="btn-outline" aria-label="关闭提示" @click="notice = ''; error = ''">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="m6 6 12 12M6 18 18 6"/></svg>
        </button>
      </div>
    </Teleport>
    <dialog ref="switchDialog" class="dialog-confirm engine-confirm" aria-labelledby="impact-title" aria-describedby="impact-message" @close="!switchDialog?.open && (pendingSwitch = null)">
      <div class="modal-title" id="impact-title">{{ pendingSwitch?.impact ? '切换到基础模式' : '停止服务并切换版本？' }}</div>
      <div class="engine-target">
        <template v-if="pendingSwitch?.from"><span>当前</span><code>{{ pendingSwitch.from }}</code></template>
        <span>目标</span><code>{{ pendingSwitch?.id }}</code>
      </div>
      <div id="impact-message">
        <p v-if="pendingSwitch?.impact" class="modal-msg">{{ pendingSwitch.impact.message }}</p>
        <p v-if="pendingSwitch?.from" class="modal-msg">{{ pendingSwitch.impact ? '原服务已恢复。继续切换会再次中断任务。' : '停止服务会中断正在运行的任务，请先保存工作。' }}切换后将自检并启动服务。</p>
      </div>
      <div class="modal-actions">
        <form method="dialog"><button autofocus class="btn-outline" type="submit">{{ pendingSwitch?.impact ? '保留当前版本' : '取消' }}</button></form>
        <button type="button" class="btn-danger" :disabled="busy" @click="confirmSwitch">{{ pendingSwitch?.impact ? '仍然切换' : '停止并切换' }}</button>
      </div>
    </dialog>
  </section>
</template>

<style scoped>
.runtime-environment { margin-block: 1rem; padding: .75rem; border: 1px solid var(--border-color, #8885); border-radius: .75rem; }
.runtime-environment summary { cursor: pointer; font-size: .875rem; }
.runtime-tools { display: grid; gap: .65rem; font-size: .8rem; }
.runtime-tools dt { font-weight: 600; }
.runtime-tools dd { margin-inline: 0; overflow-wrap: anywhere; opacity: .8; }
.engine-install-options { display: grid; gap: 1rem; margin-block: 1rem; }
.engine-install-options .field { min-width: 0; width: 100%; }
.engine-install-options select { min-width: 0; width: 100%; min-height: 48px; font-size: 1rem; }
.engine-install-options button { justify-self: start; min-height: 48px; }
@media (max-width: 768px) {
  .runtime-environment { margin: 0; padding: 0; border: 0; border-block: 1px solid var(--divider); border-radius: 0; }
  .runtime-environment summary { min-height: 44px; padding-block: 12px; font-size: var(--fs-sm); line-height: 1.5; }
  .runtime-environment[open] { padding-bottom: var(--sp-2); }
  .engine-install-options { margin: 0; gap: var(--sp-2); }
  .engine-install-options select, .engine-install-options button { min-height: 44px; }
  .engine-install-options select { padding: 8px; border-radius: var(--r-xs); }
}
@media (max-width: 719px) {
  .engine-install-options button { justify-self: stretch; }
  .engine-install-options .field { grid-template-columns: 4em minmax(0, 1fr); align-items: center; gap: var(--sp-2); }
}
@media (max-width: 359px) {
  .engine-install-options .field { grid-template-columns: minmax(0, 1fr); gap: var(--sp-1); }
}
@media (min-width: 720px) {
  .engine-install-options { grid-template-columns: 1fr 1fr auto; align-items: end; }
}
</style>
