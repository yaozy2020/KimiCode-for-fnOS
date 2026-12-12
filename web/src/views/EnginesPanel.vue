<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import KimiIcon from './KimiIcon.vue'
import { authorizedFetch } from '../api'

const PAGE_SIZE = 10
const catalogAction = `${import.meta.env.BASE_URL}api/engines/catalog`
const props = defineProps<{ stopped: boolean; autostart?: boolean }>()
const emit = defineEmits<{ changed: [] }>()
interface Release { id: string; version: string; source?: string; runtime?: string; download_source?: string; installed?: boolean }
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
  available.value = []
  notice.value = '安装方式已更改，请点击“检查官方更新”获取对应版本。'
  error.value = ''
}
interface Row extends Release { installed: boolean }
const items = ref<Release[]>([]), available = ref<Release[]>([])
const current = ref(''), bundled = ref(''), total = ref(0), page = ref(0)
const loaded = ref(false)
const busy = ref(false), stage = ref(''), error = ref(''), notice = ref('')
const availableRows = computed(() => available.value.filter(item => !item.installed))
const totalRows = computed(() => total.value + availableRows.value.length)
const pageCount = computed(() => Math.max(1, Math.ceil(totalRows.value / PAGE_SIZE)))
const rows = computed<Row[]>(() => {
  const local = items.value.map(item => ({ ...item, installed: true }))
  if (page.value !== pageCount.value - 1) return local
  return [...local, ...availableRows.value.slice(0, PAGE_SIZE - local.length).map(item => ({ ...item, installed: false }))]
})
const currentOnPage = computed(() => rows.value.some(item => item.id === current.value))
const firstActivation = computed(() => props.stopped && !current.value && total.value === 1)

async function call(path = '', body?: BodyInit) {
  const response = await authorizedFetch(`${import.meta.env.BASE_URL}api/engines${path}`, {
    method: body === undefined ? 'GET' : 'POST', body, cache: 'no-store', mode: 'same-origin',
    headers: typeof body === 'string' ? {'Content-Type':'application/json'} : {},
  })
  if (!response.ok) {
    const data = await response.json().catch(() => ({}))
    throw new Error(data.error || data.message || `管理请求失败（${response.status}）`)
  }
  return response.status === 204 ? null : response.json()
}

async function refresh(target = page.value): Promise<void> {
  const data = await call(`?offset=${target * PAGE_SIZE}&limit=${PAGE_SIZE}`)
  const nextTotal = Number(data.total) || 0
  const last = Math.max(0, Math.ceil((nextTotal + availableRows.value.length) / PAGE_SIZE) - 1)
  if (target > last) {
    page.value = last
    return refresh(last)
  }
  items.value = data.items
  total.value = nextTotal
  current.value = data.current
  bundled.value = data.bundled
  page.value = target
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
    try {
      const data = await call(`/catalog?offset=0&limit=10&runtime=${runtime.value}`)
      available.value = data.items
    } catch {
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
  void run(`正在下载并校验版本 ${id}…`, async () => {
    try {
      await call('/download', JSON.stringify({id, download_source: downloadSource.value}))
      if (cancelRequested) return
      available.value = available.value.filter(item => item.id !== id)
      emit('changed')
      notice.value = current.value ? '版本已下载并校验完成，可在停止服务后切换。' : '版本已下载并校验完成，请点击「启用此版本」继续。'
    } catch (reason) {
      if (!cancelRequested) throw reason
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
function choose(id: string) {
  if (!props.stopped || id === current.value) return
  void run('正在预检兼容性并切换版本…', async () => {
    await call('/select', JSON.stringify({id}))
    emit('changed')
    notice.value = '版本已启用。完成项目授权并启动服务后，即可打开工作台。'
  })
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
function goPage(target: number) {
  if (target < 0 || target >= pageCount.value) return
  void run(`正在读取第 ${target + 1} 页…`, async () => { await refresh(target) }, false)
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
      <p class="card-note">选择安装方式和下载源，在线获取官方稳定版本；本地校验通过后即可切换，无需先启动服务。</p>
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
      <p id="engine-install-help" class="card-note" role="status">{{ runtime === 'node' ? '需要 Node.js 24.16+，支持已适配的 Worktree。国内镜像只提供包下载，校验摘要仍从 npm 官方仓库获取；切换下载源不会更改已安装的版本。' : '从 Kimi 官方下载并核对制品清单及校验和，无需 Node.js。此安装方式暂不支持 Worktree；同版本可与 npm 方式分别安装。' }}</p>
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
          <ul class="engine-list">
            <li v-for="row in rows" :key="row.id" class="engine-row">
              <div class="engine-row-info">
                <span class="engine-version">{{ row.id }}</span>
                <span v-if="row.installed" class="engine-tags">
                  <span v-if="row.source === 'official'" class="ver-tag-pill history">官方</span>
                  <span v-if="row.id === current" class="ver-tag-pill stable">使用中</span>
                  <span v-else class="ver-tag-pill history">已安装</span>
                </span>
                <span v-if="row.installed" class="release-meta">{{ installLabel(row) }}</span>
                <span v-else-if="row.source === 'official'" class="release-meta">{{ row.runtime === 'native' ? '原生二进制' : 'npm / Node.js' }} · {{ sourceNames[downloadSource] }} · 下载后本地校验</span>
              </div>
              <button v-if="!row.installed" class="btn-outline btn-sm" type="button" :disabled="busy" :aria-label="`下载 ${row.id}`" @click="download(row.id)">下载</button>
              <button v-else-if="row.id !== current" class="btn-sm" :class="firstActivation ? 'btn-primary' : 'btn-outline'" type="button" :disabled="busy || !stopped" @click="choose(row.id)">{{ current ? '切换到此版本' : '启用此版本' }}</button>
              <button v-if="row.installed && row.id !== current" class="btn-outline btn-sm" type="button" :disabled="busy" @click="pendingRemove === row.id ? remove(row.id) : askRemove(row.id)">{{ pendingRemove === row.id ? '确认删除' : '删除' }}</button>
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
          <p class="card-note">各版本共用同一份账号凭证、设置、会话记录与工作区文件；切换前会在临时副本中完成预检，预检失败不会影响当前版本。</p>
          <p v-if="items.length && !stopped" class="card-note">切换版本前请先停止服务；在线下载可在服务运行时进行。</p>
        </template>
        <div v-if="busy && !pendingDownload" class="busy-state">
          <span class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
          <p class="card-note" role="status">{{ stage }}</p>
        </div>
        <div v-if="notice" class="notice notice-info" role="status">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>
          <span>{{ notice }}</span>
        </div>
        <div v-if="error" class="notice notice-danger" role="alert">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
          <span>{{ error }}</span>
        </div>
      </template>
    </div>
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
@media (min-width: 720px) {
  .engine-install-options { grid-template-columns: 1fr 1fr auto; align-items: end; }
}
</style>
