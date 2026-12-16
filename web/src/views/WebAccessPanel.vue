<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { errorMessage, getWebAccess, saveWebAccess, type WebAccess } from '../api'
import ActionLink from '../components/ActionLink.vue'

const props = defineProps<{ stopped: boolean; nativeWeb: boolean; canOpen?: boolean }>()
const emit = defineEmits<{ changed: [] }>()
const state = ref<WebAccess | null>(null)
const port = ref(5494)
const accessEnabled = ref(false)
const enabled = ref(false)
const password = ref('')
const visible = ref(false)
const saving = ref(false)
const loading = ref(false)
const error = ref('')
const notice = ref('')
const editable = computed(() => props.stopped && !loading.value && !saving.value && !!state.value)
const address = computed(() => {
  const activePort = state.value?.listening_port
  if (!activePort) return null
  const parts = location.hostname.split('.').map(Number)
  const privateHost = parts.length === 4 && parts.every(part => Number.isInteger(part) && part >= 0 && part <= 255)
    && (parts[0] === 10 || parts[0] === 127 || (parts[0] === 192 && parts[1] === 168) || (parts[0] === 172 && parts[1]! >= 16 && parts[1]! <= 31))
  return privateHost ? `http://${location.hostname}:${activePort}/app/kimicode/web/` : null
})

async function refresh(): Promise<void> {
  if (loading.value || saving.value) return
  loading.value = true
  error.value = ''
  try {
    state.value = await getWebAccess()
    port.value = state.value.port
    accessEnabled.value = state.value.enabled
    enabled.value = state.value.auth_enabled
    password.value = ''
    visible.value = false
  } catch (reason) {
    error.value = errorMessage(reason)
    state.value = null
  } finally {
    loading.value = false
  }
}

async function save(): Promise<void> {
  if (!editable.value) return
  saving.value = true
  error.value = ''
  notice.value = ''
  try {
    await saveWebAccess({ enabled: accessEnabled.value, port: port.value, auth_enabled: enabled.value, ...(password.value ? { password: password.value } : {}) })
    password.value = ''
    visible.value = false
    state.value = await getWebAccess()
    port.value = state.value.port
    accessEnabled.value = state.value.enabled
    enabled.value = state.value.auth_enabled
    emit('changed')
    notice.value = !accessEnabled.value ? '已关闭内网访问，旧登录会话和连接已失效。'
      : enabled.value ? '已启用内网工作台鉴权，旧登录会话已失效。' : '已开启免密内网访问，能连接此入口的人都可使用已授权工作区。'
  } catch (reason) {
    error.value = errorMessage(reason)
  } finally {
    saving.value = false
  }
}

watch(() => props.stopped, () => { void refresh() }, { immediate: true })
</script>

<template>
  <section class="card" aria-labelledby="web-access-title">
    <div class="card-title">
      <h2 class="card-title-left" id="web-access-title">Kimi Web 内网访问</h2>
      <button class="btn-outline btn-xs" type="button" :disabled="loading || saving" @click="refresh">刷新</button>
    </div>
    <div class="card-body">
      <p class="card-note">此内网入口只开放工作台，不开放管理页；Kimi Code 服务本身仅监听本机。</p>
      <div v-if="state?.error" class="notice notice-danger" role="alert">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
        <span>{{ state.error }}</span>
      </div>
      <template v-if="state?.listening_port">
        <div v-if="address" class="address-action">
          <ActionLink v-if="!nativeWeb || canOpen" :href="address" new-window>{{ nativeWeb ? '打开原生 Web' : '打开内网工作台' }}</ActionLink>
          <code class="card-note action-address">{{ address }}</code>
        </div>
        <p v-else class="card-note">内网地址：<code class="action-address">http://NAS内网IP:{{ state.listening_port }}/app/kimicode/web/</code></p>
      </template>
      <p v-else-if="!loading && state && !state.error" class="card-note">{{ state.enabled ? '此运行环境未开启独立反代监听。' : '内网访问已关闭，开启并保存后才会监听端口。' }}</p>
      <p v-if="nativeWeb" class="card-note">原生二进制仅通过此端口使用自带 Web，不支持 NAS 文件选择和 Worktree。建议开启访问鉴权。</p>
      <p v-else class="card-note">飞牛网关入口沿用管理员身份，无需重复输入此密码；“从 NAS 选择”仍需从飞牛入口使用，普通附件上传不受影响。</p>
      <details class="web-access-details" :open="stopped">
        <summary>
          <span>内网访问设置</span>
          <span class="web-access-summary-meta">
            {{ !state?.enabled ? '未开启' : stopped ? `端口 ${state.port}` : '停止服务后可修改' }}
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
          </span>
        </summary>
        <form aria-labelledby="web-access-title" method="post" action="/app/kimicode/api/web-access" @submit.prevent="save">
          <fieldset :disabled="!editable" class="web-access-fields">
            <legend class="sr-only">内网反代设置</legend>
            <div class="web-access-toggle">
              <input id="web-access-listen" v-model="accessEnabled" name="enabled" type="checkbox" aria-describedby="web-access-listen-help" />
              <label for="web-access-listen">开启内网访问</label>
            </div>
            <p id="web-access-listen-help" class="card-note">默认关闭。开启并保存后，内网设备才能通过独立端口访问工作台；关闭会断开旧连接，保留端口和鉴权设置。</p>
            <fieldset class="web-access-fields" :disabled="!accessEnabled">
              <legend class="sr-only">端口与可选鉴权</legend>
              <div class="field">
                <label class="field-label" for="web-access-port">反代端口</label>
                <input id="web-access-port" v-model.number="port" name="port" type="number" min="1025" max="65535" step="1" required aria-describedby="web-access-port-help" />
                <p id="web-access-port-help" class="card-note">默认 5494，可填写 1025–65535。端口占用时保留原设置，管理入口不受影响。</p>
              </div>
              <div class="web-access-toggle">
                <input id="web-access-enabled" v-model="enabled" name="auth_enabled" type="checkbox" aria-describedby="web-access-warning" />
                <label for="web-access-enabled">启用工作台访问鉴权</label>
              </div>
              <div v-if="enabled" class="field">
                <label class="field-label" for="web-access-password">{{ state?.password_configured ? '更换访问密码' : '设置访问密码' }}</label>
                <p id="web-access-password-help" class="card-note">8–128 个字符，不能包含控制字符或全为空白。{{ state?.password_configured ? '已保存密码不回显；留空保留。' : '启用鉴权前需要设置密码。' }}</p>
                <input id="web-access-password" v-model="password" name="password" :type="visible ? 'text' : 'password'" autocomplete="new-password" autocorrect="off" autocapitalize="none" :spellcheck="false" minlength="8" maxlength="128" :required="!state?.password_configured" aria-describedby="web-access-password-help" />
                <button class="btn-outline btn-sm" type="button" :aria-pressed="visible" aria-controls="web-access-password" @click="visible = !visible">{{ visible ? '隐藏密码' : '显示密码' }}</button>
              </div>
            </fieldset>
          </fieldset>
          <div v-if="accessEnabled" id="web-access-warning" class="notice notice-warn">
            <span>开启内网访问后可选择免密或密码鉴权。免密时，能连接此入口的人都可使用已授权工作区；关闭鉴权并保存会清除访问密码。公网访问建议启用鉴权，并通过 HTTPS 连接；本功能不会自动开放公网。</span>
          </div>
          <p v-if="!stopped" class="card-note">请先停止 Kimi 服务，再修改端口或鉴权设置。保存会使旧登录会话失效。</p>
          <div v-if="error" class="notice notice-danger" role="alert">{{ error }}</div>
          <p class="card-note" role="status" aria-live="polite">{{ notice }}</p>
          <div class="card-actions">
            <button class="btn-primary btn-sm" type="submit" :disabled="!editable">{{ saving ? '正在保存…' : '保存访问设置' }}</button>
          </div>
        </form>
      </details>
    </div>
  </section>
</template>

<style scoped>
.web-access-details { border-top: 1px solid var(--divider); }
.web-access-details summary { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 4px 12px; min-height: 44px; cursor: pointer; list-style: none; font-weight: 600; }
.web-access-details summary::-webkit-details-marker { display: none; }
.web-access-summary-meta { display: inline-flex; align-items: center; gap: 6px; color: var(--text-sub); font-size: var(--fs-sm); font-weight: 400; }
.web-access-summary-meta svg { width: 16px; height: 16px; fill: none; stroke: currentColor; stroke-width: 2; }
.web-access-details[open] .web-access-summary-meta svg { transform: rotate(90deg); }
.web-access-details form { display: grid; gap: var(--sp-3); padding-top: var(--sp-2); }
.web-access-fields { border: 0; margin: 0; padding: 0; min-width: 0; }
.web-access-fields input:not([type="checkbox"]) { font: inherit; font-size: 1rem; min-height: 48px; }
.web-access-fields input:user-invalid { border-color: var(--color-danger, #b42318); }
.web-access-toggle { display: flex; align-items: center; gap: 10px; min-height: 48px; margin-block: 12px; }
.web-access-toggle input { width: 20px; height: 20px; margin: 0; flex: none; }
.web-access-toggle label { padding-block: 12px; cursor: pointer; }
</style>
