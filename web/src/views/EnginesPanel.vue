<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import KimiIcon from './KimiIcon.vue'
import { authorizedFetch, type ServiceState } from '../api'
import { t, type MessageKey } from '../i18n'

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
const o2NodeIds = new Set(['2.11.0-o2-node', '2.11.0-o2-node-basic'])
const legacyO1NodeIds = new Set(['2.11.0-o1-node', '2.11.0-o1-node-basic'])
function adaptationTag(row: Release) {
  if (o2NodeIds.has(row.id)) return t('engines.meta.o2Node')
  if (legacyO1NodeIds.has(row.id)) return t('engines.meta.o1Legacy')
  return ''
}
interface Tool { id: string; name: string; available: boolean; path: string | null; version: string | null; reason: string | null }
interface Environment { host: Tool[]; sandbox: Tool[] | null; sandbox_status: string; node_installer: { available: boolean; path: string | null; version: string | null; reason: string | null } }
const environment = ref<Environment | null>(null), environmentBusy = ref(false), environmentError = ref('')
const REASONS = ['missing', 'permission', 'probe_failed', 'node_missing', 'node_permission', 'node_version', 'node_probe_failed'] as const
const reasonLabel = (reason: string | null | undefined): string =>
  reason && (REASONS as readonly string[]).includes(reason)
    ? t(`engines.reason.${reason}` as MessageKey)
    : t('engines.env.unverified')
async function probeEnvironment() {
  if (environmentBusy.value) return
  environmentBusy.value = true; environmentError.value = ''
  try { environment.value = await call('/environment') }
  catch (reason) { environmentError.value = reason instanceof Error ? reason.message : t('engines.env.probeFailed') }
  finally { environmentBusy.value = false }
}
function sandboxTool(id: string) { return environment.value?.sandbox?.find(tool => tool.id === id) }
function toolState(tool: Tool | undefined) { return tool?.available ? `${tool.version} · ${tool.path}` : reasonLabel(tool?.reason) }
const runtime = ref<'node' | 'native'>('node')
const npmSource = ref<'npmjs' | 'npmmirror'>('npmjs')
const downloadSource = computed(() => runtime.value === 'native' ? 'official' : npmSource.value)
const sourceLabel = (source: string): string => {
  if (source === 'npmjs') return t('engines.source.npmjs')
  if (source === 'npmmirror') return t('engines.source.npmmirror')
  if (source === 'official') return t('engines.source.official')
  return t('engines.unknownSource')
}
function installLabel(row: Release) {
  const method = row.runtime === 'node' ? t('engines.method.node') : row.runtime === 'native' ? t('engines.method.native') : t('engines.method.legacy')
  return `${method} · ${sourceLabel(row.download_source || '')}`
}
function changeRuntime() {
  const selected = runtime.value
  catalogRequestId += 1
  available.value = []
  adaptationErrors.value = {}
  notice.value = t('engines.notice.runtimeChanged')
  error.value = ''
  void enqueueRefresh().catch((reason) => {
    if (runtime.value === selected) error.value = reason instanceof Error ? reason.message : t('engines.error.operationFailed')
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
const showAdaptationHelp = computed(() =>
  releases.value.some(item => o2NodeIds.has(item.id) || legacyO1NodeIds.has(item.id)),
)
const installHelpIds = computed(() => {
  if (runtime.value !== 'node') return 'engine-install-help'
  return showAdaptationHelp.value ? 'engine-install-form-help engine-install-help' : 'engine-install-form-help'
})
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
    if (path === '/download' && (response.status === 502 || response.status === 504)) {
      throw new DownloadInterrupted()
    }
    if (path === '/download' && typeof data.error === 'string' && data.error.includes('[adaptation_unsupported]')) {
      throw new EngineAdaptationFailure(data.error)
    }
    throw new Error(data.error || data.message || t('engines.error.requestFailed', { status: response.status }))
  }
  return response.status === 204 ? null : response.json()
}

async function refresh(target = page.value): Promise<void> {
  const data = await call(`?offset=0&limit=${PAGE_SIZE}`)
  const installed: Release[] = [...data.items]
  for (let offset = PAGE_SIZE; offset < data.total; offset += PAGE_SIZE) {
    const next = await call(`?offset=${offset}&limit=${PAGE_SIZE}`)
    if (next.total !== data.total || next.current !== data.current || !next.items.length) {
      throw new Error(t('engines.error.listChanged'))
    }
    installed.push(...next.items)
  }
  items.value = installed
  activeDownload = data.downloading
  current.value = data.current || ''
  page.value = Math.min(target, pageCount.value - 1)
  loaded.value = true
}

let catalogRequestId = 0
let refreshQueue: Promise<void> = Promise.resolve()
function enqueueRefresh(target = page.value): Promise<void> {
  const task = refreshQueue.then(() => refresh(target), () => refresh(target))
  refreshQueue = task.then(() => undefined, () => undefined)
  return task
}

async function run(stageText: string, fn: () => Promise<void>, refreshAfter = true) {
  if (busy.value) return
  busy.value = true; stage.value = stageText; notice.value = ''; error.value = ''
  try {
    await fn()
    if (refreshAfter && !disposed) await enqueueRefresh()
  } catch (reason) {
    error.value = reason instanceof Error ? reason.message : t('engines.error.operationFailed')
  } finally {
    busy.value = false; stage.value = ''
  }
}

function reload() { void run(t('engines.stage.loadList'), async () => {}) }
function check() {
  const requestedRuntime = runtime.value
  const requestId = ++catalogRequestId
  void run(t('engines.stage.fetchCatalog'), async () => {
    adaptationErrors.value = {}
    const isCurrent = () => requestId === catalogRequestId && runtime.value === requestedRuntime
    try {
      const data = await call(`/catalog?offset=0&limit=10&runtime=${requestedRuntime}`)
      if (!isCurrent()) return
      available.value = data.items
      page.value = 0
    } catch {
      if (!isCurrent()) return
      // 官方目录不可用时仍展示本地版本，保留离线管理入口。
      await enqueueRefresh()
      if (!isCurrent()) return
      throw new Error(t('engines.error.catalogUnavailable'))
    }
    if (isCurrent()) notice.value = t('engines.notice.catalogFetched')
  })
}
const pendingDownload = ref<string | null>(null)
const cancellingDownload = ref(false)
let cancelRequested = false
let activeDownload: string | null | undefined
let disposed = false
let wakePoll: (() => void) | undefined
onUnmounted(() => { disposed = true; wakePoll?.() })
class DownloadInterrupted extends Error {}

async function installRelease(id: string): Promise<Release | undefined> {
  const previousBasic = items.value.some(item => item.id === `${id}-basic`)
  try {
    return await call('/download', JSON.stringify({id, download_source: downloadSource.value}))
  } catch (reason) {
    if (!(reason instanceof DownloadInterrupted || reason instanceof TypeError)) throw reason
  }
  // The installer owns the task after a disconnect. Only replay reads.
  stage.value = t('engines.stage.confirmDownload', { id })
  const deadline = performance.now() + 600_000
  while (!disposed && !cancelRequested && performance.now() < deadline) {
    try { await enqueueRefresh() } catch { break }
    if (disposed || cancelRequested) return
    if (activeDownload !== id) {
      const published = items.value.find(item => item.id === id || (!previousBasic && item.id === `${id}-basic`))
      if (published) return published
      break
    }
    await new Promise<void>(resolve => {
      const timer = window.setTimeout(resolve, 5000)
      wakePoll = () => { window.clearTimeout(timer); resolve() }
    })
    wakePoll = undefined
  }
  if (!disposed && !cancelRequested) throw new Error(t('engines.error.downloadUnknown'))
}
function download(id: string) {
  if (busy.value) return
  pendingDownload.value = id
  delete adaptationErrors.value[id]
  void run(t('engines.stage.download', { id }), async () => {
    try {
      const installed = await installRelease(id)
      if (!installed || cancelRequested || disposed) return
      if (installed.id !== id) available.value = available.value.filter(item => item.id !== id)
      emit('changed')
      if (installed.id === `${id}-basic`) {
        notice.value = t('engines.notice.basicInstalled', { version: installed.version })
      } else {
        notice.value = t(current.value ? 'engines.notice.downloadedSwitch' : 'engines.notice.downloadedEnable')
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
    notice.value = t('engines.notice.cancelled', { id })
  } catch (reason) {
    cancelRequested = false
    error.value = reason instanceof Error ? reason.message : t('engines.error.cancelFailed')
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
  const progress = t(from ? 'engines.stage.switchFrom' : 'engines.stage.switchTo', { id })
  void run(progress, async () => {
    try {
      await call('/select', JSON.stringify({ id, restart_from: from, confirm_worktree_loss: impact?.count }))
    } catch (reason) {
      // A failed restart can still leave a new version selected. Reconcile both views.
      await enqueueRefresh().catch(() => { loaded.value = false })
      if (!(reason instanceof WorktreeImpact) || !loaded.value) throw reason
      await askSwitch({ id, from, impact: reason })
      return
    } finally {
      emit('changed')
    }
    notice.value = from ? t('engines.notice.switched', { id })
      : rows.value.some(row => row.id === id && row.runtime === 'native') ? t('engines.notice.nativeEnabled')
      : props.hasProjects ? t('engines.notice.enabledStopped') : t('engines.notice.enabledNeedProject')
    try { await enqueueRefresh() }
    catch { throw new Error(t('engines.notice.refreshFailed', { notice: notice.value })) }
  }, false)
}
const pendingRemove = ref<string | null>(null)
function askRemove(id: string) {
  pendingRemove.value = pendingRemove.value === id ? null : id
}
function remove(id: string) {
  void run(t('engines.stage.remove', { id }), async () => {
    await call('/remove', JSON.stringify({ id }))
    pendingRemove.value = null
    emit('changed')
    notice.value = t('engines.notice.removed', { id })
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
        {{ t('engines.title') }}
      </h2>
      <div class="card-title-actions">
        <button class="btn-outline btn-xs" type="button" :disabled="busy" @click="reload">{{ t('engines.refresh') }}</button>
      </div>
    </div>
    <div class="card-body">
      <p class="card-note">{{ t('engines.intro') }}</p>
      <details class="runtime-environment">
        <summary>{{ t('engines.env.summary') }} <span v-if="environment?.node_installer.available">· Node.js {{ environment.node_installer.version }}</span><span v-else-if="environmentBusy">· {{ t('engines.env.probing') }}</span></summary>
        <p class="card-note">{{ t('engines.env.note') }}</p>
        <button class="btn-outline btn-xs" type="button" :disabled="environmentBusy" @click="probeEnvironment">{{ t(environmentBusy ? 'engines.env.probing' : 'engines.env.reprobe') }}</button>
        <p v-if="environmentError" class="card-note" role="alert">{{ environmentError }}</p>
        <template v-if="environment">
          <p class="card-note">{{ t('engines.env.installUses') }}{{ environment.node_installer.available ? `${environment.node_installer.version} · ${environment.node_installer.path}` : reasonLabel(environment.node_installer.reason) }}</p>
          <p v-if="environment.sandbox_status !== 'verified'" class="card-note" role="status">{{ t('engines.env.sandboxUnverified') }}</p>
          <dl class="runtime-tools">
            <div v-for="tool in environment.host" :key="tool.id">
              <dt>{{ tool.name }}</dt>
              <dd>{{ t('engines.env.host') }}{{ toolState(tool) }}</dd>
              <dd>{{ t('engines.env.project') }}{{ toolState(sandboxTool(tool.id)) }}</dd>
            </div>
          </dl>
        </template>
      </details>
      <form class="engine-install-options" :action="catalogAction" method="get" :aria-label="t('engines.form.aria')" @submit.prevent="check">
        <div class="field">
          <label class="field-label" for="engine-runtime">{{ t('engines.form.runtime') }}</label>
          <select id="engine-runtime" v-model="runtime" name="runtime" :disabled="busy" :aria-describedby="installHelpIds" @change="changeRuntime">
            <option value="node">{{ t('engines.form.runtimeNode') }}</option>
            <option value="native">{{ t('engines.form.runtimeNative') }}</option>
          </select>
        </div>
        <div class="field">
          <label class="field-label" for="engine-download-source">{{ t('engines.form.source') }}</label>
          <select v-if="runtime === 'node'" id="engine-download-source" v-model="npmSource" name="download_source" :disabled="busy" :aria-describedby="installHelpIds">
            <option value="npmjs">{{ t('engines.source.npmjs') }}</option>
            <option value="npmmirror">{{ t('engines.source.npmmirror') }}</option>
          </select>
          <select v-else id="engine-download-source" name="download_source" disabled :aria-describedby="installHelpIds">
            <option value="official">{{ t('engines.source.official') }}</option>
          </select>
        </div>
        <button class="btn-sm" :class="firstActivation ? 'btn-outline' : 'btn-primary'" type="submit" :disabled="busy">{{ t('engines.form.check') }}</button>
      </form>
      <p v-if="runtime === 'node'" id="engine-install-form-help" class="card-note" role="status">{{ t('engines.form.helpNodeBrief') }}</p>
      <template v-if="!loaded && !error">
        <div v-if="busy" class="busy-state">
          <span class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
          <p class="card-note" role="status">{{ stage }}</p>
        </div>
        <p v-else class="card-note" role="status">{{ t('engines.loading') }}</p>
      </template>
      <template v-else-if="!loaded">
        <div class="notice notice-danger" role="alert">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
          <span>{{ error }}</span>
        </div>
        <div class="actions"><button class="btn-outline btn-sm" type="button" :disabled="busy" @click="reload">{{ t('engines.reload') }}</button></div>
      </template>
      <template v-else>
        <div v-if="!rows.length" class="empty">
          <KimiIcon :size="34" />
          <p class="empty-title">{{ t('engines.empty.title') }}</p>
          <p class="card-note">{{ t('engines.empty.note') }}</p>
        </div>
        <template v-else>
          <p v-if="current && !currentOnPage" class="card-note">{{ t('engines.currentElsewhere', { id: current }) }}</p>
          <ul ref="list" class="engine-list" tabindex="-1" :aria-label="t('engines.list.aria')">
            <li v-for="row in rows" :key="row.id" class="engine-row" :class="{ 'is-current': row.id === current }">
              <div class="engine-row-info">
                <div class="engine-heading">
                  <span class="engine-version">{{ row.id }}</span>
                  <span v-if="row.installed" class="engine-tags" :class="{ 'is-active': row.id === current }">{{ t(row.id === current ? 'engines.tag.active' : 'engines.tag.installed') }}</span>
                </div>
                <span v-if="row.installed" class="release-meta"><span>{{ installLabel(row) }}</span> · <span>{{ t(row.runtime === 'native' ? 'engines.meta.nativeOnly' : supportsWorktree(row) ? 'engines.meta.worktree' : 'engines.meta.basic') }}</span><template v-if="adaptationTag(row)"> · <span>{{ adaptationTag(row) }}</span></template></span>
                <span v-else-if="row.source === 'official'" class="release-meta">{{ t(row.runtime === 'native' ? 'engines.method.native' : 'engines.method.node') }} · {{ sourceLabel(downloadSource) }}<template v-if="adaptationTag(row)"> · <span>{{ adaptationTag(row) }}</span></template></span>
              </div>
              <button v-if="!row.installed" class="btn-outline btn-sm" type="button" :disabled="busy" :aria-label="t('engines.downloadAria', { id: row.id })" :aria-describedby="adaptationErrors[row.id] ? `engine-download-error-${row.id}` : undefined" @click="download(row.id)">{{ t('engines.download') }}</button>
              <div v-else-if="row.id !== current" class="engine-actions">
                <button class="btn-sm" :class="firstActivation ? 'btn-primary' : 'btn-outline'" type="button" :disabled="!canChoose" :aria-haspopup="service === 'running' ? 'dialog' : undefined" @click="choose(row.id)">{{ t(current ? 'engines.switchTo' : 'engines.enable') }}</button>
                <button class="btn-outline btn-sm" type="button" :disabled="busy" @click="pendingRemove === row.id ? remove(row.id) : askRemove(row.id)">{{ t(pendingRemove === row.id ? 'engines.removeConfirm' : 'engines.remove') }}</button>
              </div>
              <p v-if="adaptationErrors[row.id]" class="engine-row-error" role="alert" :id="`engine-download-error-${row.id}`">{{ adaptationErrors[row.id] }}</p>
              <div v-if="pendingDownload === row.id" class="engine-download-progress">
                <div class="engine-download-heading">
                  <span class="card-note" role="status">{{ cancellingDownload ? t('engines.cancelling', { id: row.id }) : stage }}</span>
                  <button class="btn-outline btn-sm" type="button" :disabled="cancellingDownload" @click="cancelDownload">{{ t(cancellingDownload ? 'engines.cancellingShort' : 'engines.cancelDownload') }}</button>
                </div>
                <span class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
              </div>
            </li>
          </ul>
          <nav v-if="totalRows > PAGE_SIZE" class="engine-pagination" :aria-label="t('engines.pagination.aria')">
            <button class="btn-outline btn-sm" type="button" :disabled="busy || page === 0" @click="goPage(page - 1)">{{ t('engines.pagination.prev') }}</button>
            <span class="engine-page-label" role="status">{{ t('engines.pagination.label', { page: page + 1, pages: pageCount, total: totalRows }) }}</span>
            <button class="btn-outline btn-sm" type="button" :disabled="busy || page >= pageCount - 1" @click="goPage(page + 1)">{{ t('engines.pagination.next') }}</button>
          </nav>
          <p class="card-note">{{ t('engines.shareNote') }}</p>
        </template>
      </template>
      <p v-if="runtime !== 'node' || showAdaptationHelp" id="engine-install-help" class="card-note">{{ t(runtime === 'node' ? 'engines.form.helpNode' : 'engines.form.helpNative') }}</p>
    </div>
    <Teleport to="body">
      <div v-if="loaded && feedback && (!pendingDownload || error)" class="engine-feedback" :class="{ 'is-error': error }">
        <div class="busy-state">
          <span v-if="error" role="alert">{{ error }}</span>
          <span v-else role="status" aria-live="polite" aria-atomic="true">{{ feedback }}</span>
          <span v-if="busy && !error" class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
        </div>
        <button v-if="!busy || error" type="button" class="btn-outline" :aria-label="t('engines.closeNotice')" @click="notice = ''; error = ''">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="m6 6 12 12M6 18 18 6"/></svg>
        </button>
      </div>
    </Teleport>
    <dialog ref="switchDialog" class="dialog-confirm engine-confirm" aria-labelledby="impact-title" aria-describedby="impact-message" @close="!switchDialog?.open && (pendingSwitch = null)">
      <div class="modal-title" id="impact-title">{{ t(pendingSwitch?.impact ? 'engines.dialog.basicTitle' : 'engines.dialog.switchTitle') }}</div>
      <div class="engine-target">
        <template v-if="pendingSwitch?.from"><span>{{ t('engines.dialog.current') }}</span><code>{{ pendingSwitch.from }}</code></template>
        <span>{{ t('engines.dialog.target') }}</span><code>{{ pendingSwitch?.id }}</code>
      </div>
      <div id="impact-message">
        <p v-if="pendingSwitch?.impact" class="modal-msg">{{ pendingSwitch.impact.message }}</p>
        <p v-if="pendingSwitch?.from" class="modal-msg">{{ t(pendingSwitch.impact ? 'engines.dialog.restored' : 'engines.dialog.interrupt') }}{{ t('engines.dialog.afterSwitch') }}</p>
      </div>
      <div class="modal-actions">
        <form method="dialog"><button autofocus class="btn-outline" type="submit">{{ t(pendingSwitch?.impact ? 'engines.dialog.keep' : 'engines.dialog.cancel') }}</button></form>
        <button type="button" class="btn-danger" :disabled="busy" @click="confirmSwitch">{{ t(pendingSwitch?.impact ? 'engines.dialog.switchAnyway' : 'engines.dialog.stopAndSwitch') }}</button>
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
  .runtime-environment summary { min-height: 44px; padding-block: 12px; font-size: var(--fs-footnote1); line-height: 1.5; }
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
