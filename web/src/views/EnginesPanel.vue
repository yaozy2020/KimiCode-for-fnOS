<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import KimiIcon from './KimiIcon.vue'

const PAGE_SIZE = 10
const props = defineProps<{ stopped: boolean; autostart?: boolean }>()
const emit = defineEmits<{ changed: [] }>()
interface Release { id: string; version: string; source?: string; installed?: boolean }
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

async function call(path = '', body?: BodyInit) {
  const response = await fetch(`${import.meta.env.BASE_URL}api/engines${path}`, {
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

function reload() { void run('正在加载引擎列表…', async () => {}) }
function check() {
  void run('正在获取官方版本目录…', async () => {
    try {
      const data = await call('/catalog?offset=0&limit=10')
      available.value = data.items
    } catch {
      throw new Error('暂时无法获取官方版本目录，请检查网络后重试。')
    }
    notice.value = '已获取最新官方版本列表。'
  })
}
function download(id: string) {
  void run(`正在下载并校验版本 ${id}…`, async () => {
    await call('/download', JSON.stringify({id}))
    available.value = available.value.filter(item => item.id !== id)
    emit('changed')
    notice.value = '版本已下载并校验完成，可随时切换使用。'
  })
}
function choose(id: string) {
  if (!props.stopped || id === current.value) return
  void run('正在预检兼容性并切换版本…', async () => {
    await call('/select', JSON.stringify({id}))
    emit('changed')
    notice.value = '已切换，启动服务后即可打开工作台。'
  })
}
function goPage(target: number) {
  if (target < 0 || target >= pageCount.value) return
  void run(`正在读取第 ${target + 1} 页…`, async () => { await refresh(target) }, false)
}
onMounted(() => {
  if (props.autostart) check()
  else void reload()
})
</script>

<template>
  <section class="card engine-panel" aria-labelledby="engine-panel-title">
    <div class="card-title">
      <h2 class="card-title-left" id="engine-panel-title">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4.5 16.5c-1.5 1.26-2 5-2 5s3.74-.5 5-2c.71-.84.7-2.13-.09-2.91a2.18 2.18 0 0 0-2.91-.09zM12 15l-3-3a22 22 0 0 1 2-3.95A12.88 12.88 0 0 1 22 2c0 2.72-.78 7.5-6 11a22.35 22.35 0 0 1-4 2z"/></svg>
        引擎版本
      </h2>
      <div class="card-title-actions">
        <button class="btn-outline btn-xs" type="button" :disabled="busy" @click="reload">刷新</button>
        <button class="btn-primary btn-xs" type="button" :disabled="busy" @click="check">检查官方更新</button>
      </div>
    </div>
    <div class="card-body">
      <p class="card-note">从官方源在线获取引擎版本，本地校验通过后即可切换使用；无需启动服务即可完成安装、切换与后续配置。</p>
      <template v-if="!loaded && !error">
        <div v-if="busy" class="busy-state">
          <span class="progress-track" aria-hidden="true"><span class="progress-bar"></span></span>
          <p class="card-note" role="status">{{ stage }}</p>
        </div>
        <p v-else class="card-note" role="status">正在加载引擎列表…</p>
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
          <p class="empty-title">尚未安装引擎</p>
          <p class="card-note">点击“检查官方更新”即可在此内嵌查看并选择官方版本。</p>
          <div class="actions"><button class="btn-primary btn-sm" type="button" :disabled="busy" @click="check">检查官方更新</button></div>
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
                <span v-else-if="row.source === 'official'" class="release-meta">官方 · 下载后本地校验</span>
              </div>
              <button v-if="!row.installed" class="btn-outline btn-sm" type="button" :disabled="busy" @click="download(row.id)">下载 {{ row.id }}</button>
              <button v-else-if="row.id !== current" class="btn-outline btn-sm" type="button" :disabled="busy || !stopped" @click="choose(row.id)">切换到此版本</button>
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
        <div v-if="busy" class="busy-state">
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
