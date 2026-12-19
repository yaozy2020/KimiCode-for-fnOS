<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { errorMessage, getWebAccess, saveWebAccess, type WebAccess } from '../api'
import ActionLink from '../components/ActionLink.vue'
import { t } from '../i18n'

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
    notice.value = !accessEnabled.value ? t('webAccess.savedClosed')
      : enabled.value ? t('webAccess.savedAuth') : t('webAccess.savedOpen')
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
      <h2 class="card-title-left" id="web-access-title">{{ t('webAccess.title') }}</h2>
      <button class="btn-outline btn-xs" type="button" :disabled="loading || saving" @click="refresh">{{ t('webAccess.refresh') }}</button>
    </div>
    <div class="card-body">
      <p class="card-note">{{ t('webAccess.intro') }}</p>
      <div v-if="state?.error" class="notice notice-danger" role="alert">
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
        <span>{{ state.error }}</span>
      </div>
      <template v-if="state?.listening_port">
        <div v-if="address" class="address-action">
          <ActionLink v-if="!nativeWeb || canOpen" :href="address" new-window>{{ t(nativeWeb ? 'webAccess.openNative' : 'webAccess.openLan') }}</ActionLink>
          <code class="card-note action-address">{{ address }}</code>
        </div>
        <p v-else class="card-note">{{ t('webAccess.lanAddress') }}<code class="action-address">{{ t('webAccess.lanAddressSample', { port: state.listening_port }) }}</code></p>
      </template>
      <p v-else-if="!loading && state && !state.error" class="card-note">{{ t(state.enabled ? 'webAccess.notListening' : 'webAccess.closed') }}</p>
      <p v-if="nativeWeb" class="card-note">{{ t('webAccess.nativeNote') }}</p>
      <p v-else class="card-note">{{ t('webAccess.gatewayNote') }}</p>
      <details class="web-access-details" :open="stopped">
        <summary>
          <span>{{ t('webAccess.settings') }}</span>
          <span class="web-access-summary-meta">
            {{ !state?.enabled ? t('webAccess.summaryOff') : stopped ? t('webAccess.summaryPort', { port: state.port }) : t('webAccess.summaryStopped') }}
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
          </span>
        </summary>
        <form aria-labelledby="web-access-title" method="post" action="/app/kimicode/api/web-access" @submit.prevent="save">
          <fieldset :disabled="!editable" class="web-access-fields">
            <legend class="sr-only">{{ t('webAccess.legendProxy') }}</legend>
            <div class="web-access-toggle">
              <input id="web-access-listen" v-model="accessEnabled" name="enabled" type="checkbox" aria-describedby="web-access-listen-help" />
              <label for="web-access-listen">{{ t('webAccess.enableListen') }}</label>
            </div>
            <p id="web-access-listen-help" class="card-note">{{ t('webAccess.listenHelp') }}</p>
            <fieldset class="web-access-fields" :disabled="!accessEnabled">
              <legend class="sr-only">{{ t('webAccess.legendAuth') }}</legend>
              <div class="field">
                <label class="field-label" for="web-access-port">{{ t('webAccess.portLabel') }}</label>
                <input id="web-access-port" v-model.number="port" name="port" type="number" min="1025" max="65535" step="1" required aria-describedby="web-access-port-help" />
                <p id="web-access-port-help" class="card-note">{{ t('webAccess.portHelp') }}</p>
              </div>
              <div class="web-access-toggle">
                <input id="web-access-enabled" v-model="enabled" name="auth_enabled" type="checkbox" aria-describedby="web-access-warning" />
                <label for="web-access-enabled">{{ t('webAccess.enableAuth') }}</label>
              </div>
              <div v-if="enabled" class="field">
                <label class="field-label" for="web-access-password">{{ t(state?.password_configured ? 'webAccess.passwordChange' : 'webAccess.passwordSet') }}</label>
                <p id="web-access-password-help" class="card-note">{{ t('webAccess.passwordHelp') }}{{ t(state?.password_configured ? 'webAccess.passwordKept' : 'webAccess.passwordRequired') }}</p>
                <input id="web-access-password" v-model="password" name="password" :type="visible ? 'text' : 'password'" autocomplete="new-password" autocorrect="off" autocapitalize="none" :spellcheck="false" minlength="8" maxlength="128" :required="!state?.password_configured" aria-describedby="web-access-password-help" />
                <button class="btn-outline btn-sm" type="button" :aria-pressed="visible" aria-controls="web-access-password" @click="visible = !visible">{{ t(visible ? 'webAccess.hidePassword' : 'webAccess.showPassword') }}</button>
              </div>
            </fieldset>
          </fieldset>
          <div v-if="accessEnabled" id="web-access-warning" class="notice notice-warn">
            <span>{{ t('webAccess.warning') }}</span>
          </div>
          <p v-if="!stopped" class="card-note">{{ t('webAccess.stopFirst') }}</p>
          <div v-if="error" class="notice notice-danger" role="alert">{{ error }}</div>
          <p class="card-note" role="status" aria-live="polite">{{ notice }}</p>
          <div class="card-actions">
            <button class="btn-primary btn-sm" type="submit" :disabled="!editable">{{ saving ? t('webAccess.saving') : t('webAccess.save') }}</button>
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
.web-access-summary-meta { display: inline-flex; align-items: center; gap: 6px; color: var(--text-sub); font-size: var(--fs-footnote1); font-weight: 400; }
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
