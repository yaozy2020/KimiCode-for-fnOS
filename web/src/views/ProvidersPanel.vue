<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import {
  classifyDiscoverError, createProvider, deleteProvider, discoverProviderModels, errorMessage,
  getProvider, getProviderModels, getProviders, updateProvider,
  type DiscoveredModel, type DiscoverErrorInfo, type Provider, type ProviderInput, type ProviderModel,
} from '../api'
import { resolvedTheme, setThemePreference, setUiStyle, themePreference, uiStyle, type ThemePreference } from '../theme'
import type { UiStyle } from 'fnos-console-ui/theme'
import { currentLocale, setLocaleMode, t, type Locale, type MessageKey } from '../i18n'

interface ModelForm {
  key: number
  model: string
  displayName: string
  maxContextSize: string
  capabilities: string[]
  supportEfforts: string[]
  defaultEffort?: string
  maxOutputSize?: number
  adaptiveThinking?: boolean
  advancedOpen: boolean
}

interface ProviderForm {
  id: string
  type: string
  apiKey: string
  baseUrl: string
  defaultModel: string
  models: ModelForm[]
  hasApiKey: boolean
  clearApiKey: boolean
}

const props = defineProps<{
  engineInstalled: boolean
  engineSelected: boolean
}>()
const engineReady = computed(() => props.engineInstalled && props.engineSelected)
// 带文案的选项表用 computed，切换语言后标签跟着更新。
const themeChoices = computed(() => ([
  { value: 'system' as const, label: t('appearance.theme.system'), description: t('appearance.theme.systemDesc') },
  { value: 'light' as const, label: t('appearance.theme.light'), description: t('appearance.theme.lightDesc') },
  { value: 'dark' as const, label: t('appearance.theme.dark'), description: t('appearance.theme.darkDesc') },
]))
const styleChoices = computed(() => ([
  { value: 'miuix' as const, label: t('appearance.style.miuix'), description: t('appearance.style.miuixDesc') },
  { value: 'fnos' as const, label: t('appearance.style.fnos'), description: t('appearance.style.fnosDesc') },
]))
const localeChoices = computed(() => ([
  { value: 'zh-CN' as const, label: t('appearance.lang.zh'), description: t('appearance.lang.zhDesc') },
  { value: 'en' as const, label: t('appearance.lang.en'), description: t('appearance.lang.enDesc') },
]))
const themeNotice = ref('')
function chooseLocale(value: Locale): void {
  setLocaleMode(value)
  themeNotice.value = t('appearance.notice.localeSaved')
}
const resolvedThemeLabel = computed(() => t(resolvedTheme.value === 'dark' ? 'appearance.resolved.dark' : 'appearance.resolved.light'))
function chooseStyle(value: UiStyle): void {
  setUiStyle(value)
  themeNotice.value = t('appearance.notice.styleSaved')
}
function chooseTheme(value: ThemePreference): void {
  themeNotice.value = setThemePreference(value)
    ? t('appearance.notice.themeSaved', { theme: resolvedThemeLabel.value })
    : t('appearance.notice.themeUnsaved', { theme: resolvedThemeLabel.value })
}
const types = [
  ['openai', 'OpenAI Chat Completions'],
  ['openai_responses', 'OpenAI Responses'],
  ['kimi', 'Kimi / Moonshot'],
  ['anthropic', 'Anthropic Messages'],
  ['google-genai', 'Google GenAI'],
  ['vertexai', 'Google Vertex AI'],
] as const
const defaultBaseUrls: Record<string, string> = {
  openai: 'https://api.openai.com/v1',
  openai_responses: 'https://api.openai.com/v1',
  kimi: 'https://api.moonshot.ai/v1',
  anthropic: 'https://api.anthropic.com',
  'google-genai': '',
  vertexai: '',
}
const providerPresets = [
  { key: 'custom', labelKey: 'providers.preset.custom' as const, id: '', type: 'openai', baseUrl: 'https://api.openai.com/v1' },
  { key: 'kimi', label: 'Kimi For Coding', id: 'kimi-for-coding', type: 'kimi', baseUrl: 'https://api.kimi.com/coding/v1' },
  { key: 'deepseek', label: 'DeepSeek', id: 'deepseek', type: 'openai', baseUrl: 'https://api.deepseek.com/v1' },
  { key: 'openrouter', label: 'OpenRouter', id: 'openrouter', type: 'openai', baseUrl: 'https://openrouter.ai/api/v1' },
  { key: 'anthropic', label: 'Anthropic', id: 'anthropic', type: 'anthropic', baseUrl: 'https://api.anthropic.com' },
] as const
const capabilityKeys = ['tool_use', 'dynamically_loaded_tools', 'thinking', 'always_thinking', 'image_in', 'video_in', 'audio_in'] as const
const capabilities = computed(() => capabilityKeys.map((value) => [
  value,
  t(`capability.${value}` as MessageKey),
  t(`capability.${value}Desc` as MessageKey),
] as const))
const effortKeys = ['low', 'medium', 'high', 'xhigh', 'max'] as const
const efforts = computed(() => effortKeys.map((value) => [value, t(`effort.${value}` as MessageKey)] as const))
const providers = ref<Provider[]>([])
const models = ref<ProviderModel[]>([])
const loading = ref(false)
const loadError = ref('')
const notice = ref('')
const editing = ref(false)
const editingId = ref('')
const saving = ref(false)
const deleting = ref(false)
const confirmingDelete = ref(false)
const rowBusy = ref('')
const formError = ref('')
const invalidField = ref('')
const errorSummary = ref<HTMLElement>()
const listHeading = ref<HTMLElement>()
const showApiKey = ref(false)
const selectedPreset = ref('custom')
const previousDefaultBaseUrl = ref('https://api.openai.com/v1')
const discovering = ref(false)
const discoverError = ref<DiscoverErrorInfo | null>(null)
const discoverNotice = ref('')
const discoveredModels = ref<DiscoveredModel[]>([])
const selectedDiscoveredIds = ref<string[]>([])
const discoverPanelOpen = ref(false)
const discoverFilteredCount = ref(0)
let modelKey = 0
let loadSequence = 0
let editSequence = 0
let discoverSequence = 0

const customProviders = computed(() => providers.value.filter(item => !item.id.startsWith('managed:')))
const managedCount = computed(() => providers.value.length - customProviders.value.length)
const defaultModels = computed(() => [...new Set(form.value.models.map(item => item.model.trim()).filter(Boolean))])
const form = ref<ProviderForm>(emptyForm())
const isVertexAi = computed(() => form.value.type === 'vertexai')
const existingModelIds = computed(() => new Set(form.value.models.map(item => item.model.trim()).filter(Boolean)))
const availableDiscoveredModels = computed(() => discoveredModels.value.filter(item => !existingModelIds.value.has(item.id)))
const selectedAvailableModels = computed(() => {
  const selected = new Set(selectedDiscoveredIds.value)
  return availableDiscoveredModels.value.filter(item => selected.has(item.id))
})

function resetDiscoverState(): void {
  discoverSequence += 1
  discovering.value = false
  discoverError.value = null
  discoverNotice.value = ''
  discoveredModels.value = []
  selectedDiscoveredIds.value = []
  discoverPanelOpen.value = false
  discoverFilteredCount.value = 0
}

function emptyModel(): ModelForm {
  return {
    key: ++modelKey,
    model: '',
    displayName: '',
    maxContextSize: '128000',
    capabilities: [],
    supportEfforts: [],
    advancedOpen: false,
  }
}

function emptyForm(): ProviderForm {
  return {
    id: '', type: 'openai', apiKey: '', baseUrl: 'https://api.openai.com/v1', defaultModel: '', models: [emptyModel()],
    hasApiKey: false, clearApiKey: false,
  }
}

async function load(): Promise<void> {
  if (!engineReady.value || loading.value) return
  const sequence = ++loadSequence
  loading.value = true
  loadError.value = ''
  try {
    const [nextProviders, nextModels] = await Promise.all([getProviders(), getProviderModels()])
    if (sequence !== loadSequence) return
    providers.value = nextProviders
    models.value = nextModels
  } catch (error) {
    if (sequence === loadSequence) loadError.value = errorMessage(error)
  } finally {
    if (sequence === loadSequence) loading.value = false
  }
}

function addProvider(): void {
  editSequence += 1
  resetDiscoverState()
  form.value = emptyForm()
  selectedPreset.value = 'custom'
  previousDefaultBaseUrl.value = 'https://api.openai.com/v1'
  editingId.value = ''
  editing.value = true
  confirmingDelete.value = false
  formError.value = ''
  invalidField.value = ''
  showApiKey.value = false
  notice.value = ''
}

async function editProvider(provider: Provider): Promise<void> {
  if (rowBusy.value || provider.id.startsWith('managed:')) return
  const sequence = ++editSequence
  rowBusy.value = provider.id
  loadError.value = ''
  notice.value = ''
  resetDiscoverState()
  try {
    const [detail, nextModels] = await Promise.all([getProvider(provider.id), getProviderModels()])
    if (sequence !== editSequence) return
    models.value = nextModels
    const prefix = `${provider.id}/`
    const rows = nextModels.filter(item => item.provider === provider.id).map(item => ({
      key: ++modelKey,
      model: item.model.startsWith(prefix) ? item.model.slice(prefix.length) : item.model,
      displayName: item.display_name ?? '',
      maxContextSize: String(item.max_context_size),
      capabilities: [...(item.capabilities ?? [])],
      supportEfforts: [...(item.support_efforts ?? [])],
      defaultEffort: item.default_effort,
      maxOutputSize: item.max_output_size,
      adaptiveThinking: item.adaptive_thinking,
      advancedOpen: Boolean(item.capabilities?.length || item.support_efforts?.length),
    }))
    form.value = {
      id: detail.id,
      type: detail.type,
      apiKey: '',
      baseUrl: detail.base_url ?? '',
      defaultModel: detail.default_model?.startsWith(prefix) ? detail.default_model.slice(prefix.length) : '',
      models: rows.length ? rows : [emptyModel()],
      hasApiKey: detail.has_api_key,
      clearApiKey: false,
    }
    selectedPreset.value = 'custom'
    previousDefaultBaseUrl.value = defaultBaseUrls[detail.type] ?? ''
    editingId.value = provider.id
    editing.value = true
    confirmingDelete.value = false
    formError.value = ''
    invalidField.value = ''
    showApiKey.value = false
  } catch (error) {
    if (sequence === editSequence) loadError.value = errorMessage(error)
  } finally {
    if (rowBusy.value === provider.id) rowBusy.value = ''
  }
}

function cancelEdit(): void {
  if (saving.value || deleting.value) return
  editSequence += 1
  resetDiscoverState()
  editing.value = false
  confirmingDelete.value = false
  formError.value = ''
}

function addModel(): void {
  form.value.models.push(emptyModel())
}

function removeModel(index: number): void {
  if (form.value.models.length <= 1) return
  const [removed] = form.value.models.splice(index, 1)
  if (removed?.model.trim() === form.value.defaultModel) form.value.defaultModel = ''
}

async function discoverModels(): Promise<void> {
  if (discovering.value || saving.value || deleting.value || isVertexAi.value) return
  discoverError.value = null
  discoverNotice.value = ''
  discoveredModels.value = []
  selectedDiscoveredIds.value = []
  discoverPanelOpen.value = false
  discoverFilteredCount.value = 0

  const baseUrl = form.value.baseUrl.trim()
  if (baseUrl) {
    try {
      const url = new URL(baseUrl)
      if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) throw new Error()
    } catch {
      discoverError.value = {
        category: 'validation',
        label: t('providers.discover.badUrl'),
        message: t('providers.discover.badUrlMessage'),
      }
      invalidField.value = 'provider-base-url'
      return
    }
  }

  const sequence = ++discoverSequence
  discovering.value = true
  try {
    const newApiKey = !form.value.clearApiKey ? form.value.apiKey.trim() : ''
    const result = await discoverProviderModels({
      ...(editingId.value ? { provider_id: editingId.value } : {}),
      type: form.value.type,
      base_url: baseUrl,
      ...(newApiKey ? { api_key: newApiKey } : {}),
    })
    if (sequence !== discoverSequence) return

    const seen = new Set<string>()
    const deduped: DiscoveredModel[] = []
    for (const item of result.items) {
      if (seen.has(item.id)) continue
      seen.add(item.id)
      deduped.push(item)
    }

    if (!deduped.length) {
      discoverNotice.value = t('providers.discover.noModels')
      return
    }

    const existing = existingModelIds.value
    const fresh = deduped.filter(item => !existing.has(item.id))
    discoverFilteredCount.value = result.items.length - fresh.length

    if (!fresh.length) {
      discoverNotice.value = t('providers.discover.allExisting', { count: deduped.length })
      return
    }

    discoveredModels.value = fresh
    selectedDiscoveredIds.value = fresh.map(item => item.id)
    discoverPanelOpen.value = true
  } catch (error) {
    if (sequence !== discoverSequence) return
    discoverError.value = classifyDiscoverError(error)
  } finally {
    if (sequence === discoverSequence) discovering.value = false
  }
}

function selectAllDiscovered(): void {
  selectedDiscoveredIds.value = availableDiscoveredModels.value.map(item => item.id)
}

function clearAllDiscovered(): void {
  selectedDiscoveredIds.value = []
}

function addSelectedDiscoveredModels(): void {
  const chosen = selectedAvailableModels.value
  if (!chosen.length) return
  const chosenIds = new Set(chosen.map(item => item.id))
  const preserved = form.value.models.filter(item => (
    item.model.trim() || item.displayName.trim() || item.capabilities.length > 0 || item.supportEfforts.length > 0
  ))
  const addedRows: ModelForm[] = chosen.map(item => ({
    key: ++modelKey,
    model: item.id,
    displayName: '',
    maxContextSize: '256000',
    capabilities: [],
    supportEfforts: [],
    advancedOpen: false,
  }))
  form.value.models = [...preserved, ...addedRows]
  discoveredModels.value = discoveredModels.value.filter(item => !chosenIds.has(item.id))
  selectedDiscoveredIds.value = selectedDiscoveredIds.value.filter(id => !chosenIds.has(id))
  if (!availableDiscoveredModels.value.length) discoverPanelOpen.value = false
  discoverNotice.value = t('providers.discover.added', { count: addedRows.length })
}

function applyPreset(key: string): void {
  const preset = providerPresets.find(item => item.key === key) ?? providerPresets[0]!
  selectedPreset.value = preset.key
  previousDefaultBaseUrl.value = preset.baseUrl
  form.value.id = preset.id
  form.value.type = preset.type
  form.value.baseUrl = preset.baseUrl
  resetDiscoverState()
}

function onTypeChange(): void {
  if (!form.value.baseUrl.trim() || form.value.baseUrl === previousDefaultBaseUrl.value) {
    form.value.baseUrl = defaultBaseUrls[form.value.type] ?? ''
  }
  previousDefaultBaseUrl.value = defaultBaseUrls[form.value.type] ?? ''
  selectedPreset.value = 'custom'
  resetDiscoverState()
}

function onAdvancedToggle(model: ModelForm, event: Event): void {
  model.advancedOpen = (event.target as HTMLDetailsElement).open
}

async function showError(message: string, field = ''): Promise<void> {
  formError.value = message
  invalidField.value = field
  await nextTick()
  if (field) document.getElementById(field)?.focus()
  else errorSummary.value?.focus()
}

// 校验结果带键与模型键，出错字段由键直接决定。
// 早先靠匹配提示文案里的中文片段反推字段，改语言后会失效。
interface ValidationError {
  key: MessageKey
  params?: Record<string, string | number>
  modelKey?: number
}

function validate(): ValidationError | null {
  const current = form.value
  if (!current.id.trim()) return { key: 'providers.error.idRequired' }
  if (!/^[\p{L}\p{N}][\p{L}\p{N}\-_ ]*$/u.test(current.id.trim())) return { key: 'providers.error.idFormat' }
  if (!editingId.value && current.type !== 'vertexai' && !current.apiKey.trim()) return { key: 'providers.error.apiKeyRequired' }
  if (current.baseUrl.trim()) {
    try {
      const url = new URL(current.baseUrl.trim())
      if (!['http:', 'https:'].includes(url.protocol) || url.username || url.password) throw new Error()
    } catch {
      return { key: 'providers.error.baseUrl' }
    }
  }
  const ids = new Set<string>()
  for (const model of current.models) {
    const id = model.model.trim()
    if (!id) return { key: 'providers.error.modelIdRequired', modelKey: model.key }
    if (ids.has(id)) return { key: 'providers.error.modelDuplicate', params: { id }, modelKey: model.key }
    ids.add(id)
    if (!/^\d+$/.test(model.maxContextSize.trim()) || Number(model.maxContextSize) < 1 || !Number.isSafeInteger(Number(model.maxContextSize))) {
      return { key: 'providers.error.contextPositive', params: { id }, modelKey: model.key }
    }
    if (model.supportEfforts.length && !model.capabilities.some(item => item === 'thinking' || item === 'always_thinking')) {
      return { key: 'providers.error.effortNeedsThinking', params: { id }, modelKey: model.key }
    }
    if (model.capabilities.includes('dynamically_loaded_tools') && !model.capabilities.includes('tool_use')) {
      return { key: 'providers.error.dynamicNeedsToolUse', params: { id }, modelKey: model.key }
    }
  }
  return null
}

function invalidFieldFor(error: ValidationError): string {
  const openAdvanced = () => {
    const model = form.value.models.find(item => item.key === error.modelKey)
    if (model) model.advancedOpen = true
  }
  switch (error.key) {
    case 'providers.error.idRequired':
    case 'providers.error.idFormat':
      return 'provider-id'
    case 'providers.error.apiKeyRequired':
      return 'provider-api-key'
    case 'providers.error.baseUrl':
      return 'provider-base-url'
    case 'providers.error.modelIdRequired':
    case 'providers.error.modelDuplicate':
      return error.modelKey === undefined ? '' : `model-${error.modelKey}-id`
    case 'providers.error.effortNeedsThinking':
      openAdvanced()
      return `model-${error.modelKey}-thinking`
    case 'providers.error.dynamicNeedsToolUse':
      openAdvanced()
      return `model-${error.modelKey}-dynamically_loaded_tools`
    case 'providers.error.contextPositive':
      return `model-${error.modelKey}-context`
    default:
      return ''
  }
}

function input(): ProviderInput {
  const current = form.value
  const defaultModel = current.defaultModel && defaultModels.value.includes(current.defaultModel)
    ? current.defaultModel
    : current.models[0]?.model.trim()
  return {
    id: current.id.trim(),
    type: current.type,
    ...(current.clearApiKey ? { api_key: '' } : current.apiKey.trim() ? { api_key: current.apiKey.trim() } : {}),
    ...(current.baseUrl.trim() ? { base_url: current.baseUrl.trim() } : {}),
    ...(defaultModel ? { default_model: defaultModel } : {}),
    models: current.models.map(model => ({
      model: model.model.trim(),
      max_context_size: Number(model.maxContextSize),
      ...(model.displayName.trim() ? { display_name: model.displayName.trim() } : {}),
      ...(model.capabilities.length ? { capabilities: [...model.capabilities] } : {}),
      ...(model.supportEfforts.length ? { support_efforts: [...model.supportEfforts] } : {}),
      ...(model.defaultEffort !== undefined ? { default_effort: model.defaultEffort } : {}),
      ...(model.maxOutputSize !== undefined ? { max_output_size: model.maxOutputSize } : {}),
      ...(model.adaptiveThinking !== undefined ? { adaptive_thinking: model.adaptiveThinking } : {}),
    })),
  }
}

async function save(): Promise<void> {
  if (saving.value || deleting.value) return
  formError.value = ''
  invalidField.value = ''
  const invalid = validate()
  if (invalid) {
    await showError(t(invalid.key, invalid.params), invalidFieldFor(invalid))
    return
  }
  saving.value = true
  try {
    if (editingId.value) await updateProvider(editingId.value, input())
    else await createProvider(input())
    const message = t(editingId.value ? 'providers.notice.saved' : 'providers.notice.created', { id: form.value.id })
    resetDiscoverState()
    editing.value = false
    await load()
    notice.value = message
    await nextTick()
    listHeading.value?.focus()
  } catch (error) {
    await showError(errorMessage(error))
  } finally {
    saving.value = false
  }
}

async function remove(): Promise<void> {
  if (!editingId.value || saving.value || deleting.value) return
  deleting.value = true
  formError.value = ''
  try {
    await deleteProvider(editingId.value)
    const id = editingId.value
    resetDiscoverState()
    editing.value = false
    confirmingDelete.value = false
    await load()
    notice.value = t('providers.notice.deleted', { id })
    await nextTick()
    listHeading.value?.focus()
  } catch (error) {
    await showError(errorMessage(error))
  } finally {
    deleting.value = false
  }
}

watch(engineReady, ready => {
  loadSequence += 1
  editSequence += 1
  rowBusy.value = ''
  loading.value = false
  if (ready) void load()
  else {
    resetDiscoverState()
    providers.value = []
    models.value = []
    editing.value = false
    loadError.value = ''
  }
})

onMounted(load)
</script>

<template>
  <div class="providers-panel">
    <section class="card" aria-labelledby="appearance-title">
      <div class="card-title">
        <h2 class="card-title-left" id="appearance-title">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M4.9 4.9l1.4 1.4m11.4 11.4 1.4 1.4M2 12h2m16 0h2M4.9 19.1l1.4-1.4m11.4-11.4 1.4-1.4"/></svg>
          {{ t('appearance.title') }}
        </h2>
      </div>
      <div class="card-body">
        <fieldset class="theme-options">
          <legend>{{ t('appearance.theme.legend') }}</legend>
          <label v-for="choice in themeChoices" :key="choice.value" class="theme-option" :class="{ 'is-selected': themePreference === choice.value }">
            <input type="radio" name="theme" :value="choice.value" :checked="themePreference === choice.value" @change="chooseTheme(choice.value)" />
            <span><strong>{{ choice.label }}</strong><small>{{ choice.description }}</small></span>
          </label>
        </fieldset>
        <fieldset class="theme-options theme-options-two">
          <legend>{{ t('appearance.style.legend') }}</legend>
          <label v-for="choice in styleChoices" :key="choice.value" class="theme-option" :class="{ 'is-selected': uiStyle === choice.value }">
            <input type="radio" name="ui-style" :value="choice.value" :checked="uiStyle === choice.value" @change="chooseStyle(choice.value)" />
            <span><strong>{{ choice.label }}</strong><small>{{ choice.description }}</small></span>
          </label>
        </fieldset>
        <fieldset class="theme-options theme-options-two">
          <legend>{{ t('appearance.lang.legend') }}</legend>
          <label v-for="choice in localeChoices" :key="choice.value" class="theme-option" :class="{ 'is-selected': currentLocale === choice.value }">
            <input type="radio" name="ui-locale" :value="choice.value" :checked="currentLocale === choice.value" @change="chooseLocale(choice.value)" />
            <span><strong>{{ choice.label }}</strong><small>{{ choice.description }}</small></span>
          </label>
        </fieldset>
        <p class="card-note" role="status">{{ t('appearance.current', { theme: resolvedThemeLabel }) }}</p>
        <p v-if="themeNotice" class="notice notice-info" role="status">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>
          <span>{{ themeNotice }}</span>
        </p>
      </div>
    </section>
    <div v-if="!engineReady" class="notice notice-warn" role="status">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M12 9v4m0 4h.01M10.3 3.9 1.8 18a2 2 0 0 0 1.7 3h17a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"/></svg>
      <span>{{ t(!engineInstalled ? 'providers.needEngineInstalled' : 'providers.needEngineSelected') }}</span>
    </div>
    <div v-if="notice" class="notice notice-info" role="status">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>
      <span>{{ notice }}</span>
    </div>
    <div v-if="loadError" class="notice notice-danger" role="alert">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
      <span>{{ loadError }}</span>
      <button class="btn-outline btn-sm" type="button" :disabled="loading || !engineReady" @click="load">{{ t('providers.retry') }}</button>
    </div>

    <section v-if="!editing" class="card" aria-labelledby="provider-list-title">
      <div class="card-title">
        <h2 ref="listHeading" class="card-title-left" id="provider-list-title" tabindex="-1">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4 7h16M4 17h16"/><circle cx="8" cy="7" r="2"/><circle cx="16" cy="17" r="2"/></svg>
          {{ t('providers.title') }}
        </h2>
        <div class="actions">
          <button class="btn-outline btn-xs" type="button" :disabled="loading || !engineReady" @click="load">{{ t(loading ? 'providers.loading' : 'providers.refresh') }}</button>
          <button class="btn-primary btn-xs" type="button" :disabled="loading || !engineReady" @click="addProvider">{{ t('providers.add') }}</button>
        </div>
      </div>
      <div class="card-body">
        <p class="card-note">{{ t('providers.note') }}</p>
        <p v-if="loading && !providers.length" class="card-note" role="status">{{ t('providers.loadingList') }}</p>
        <div v-else-if="!customProviders.length" class="empty provider-empty">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M4 7h16M4 17h16"/><circle cx="8" cy="7" r="2"/><circle cx="16" cy="17" r="2"/></svg>
          <p class="empty-title">{{ t('providers.empty.title') }}</p>
          <p class="card-note">{{ t('providers.empty.note') }}</p>
          <button class="btn-primary btn-sm" type="button" :disabled="!engineReady" @click="addProvider">{{ t('providers.addFirst') }}</button>
        </div>
        <ul v-else class="provider-list">
          <li v-for="provider in customProviders" :key="provider.id" class="provider-row">
            <div class="provider-summary">
              <strong>{{ provider.id }}</strong>
              <span class="provider-meta">{{ provider.type }} · {{ t('providers.modelCount', { count: provider.models?.length ?? models.filter(item => item.provider === provider.id).length }) }}</span>
              <code v-if="provider.base_url">{{ provider.base_url }}</code>
            </div>
            <div class="provider-row-actions">
              <span class="provider-status" :data-state="provider.status">{{ t(provider.status === 'connected' ? 'providers.status.configured' : provider.status === 'error' ? 'providers.status.error' : 'providers.status.pending') }}</span>
              <button class="btn-outline btn-sm" type="button" :disabled="!engineReady || !!rowBusy" @click="editProvider(provider)">{{ t(rowBusy === provider.id ? 'providers.loading' : 'providers.edit') }}</button>
            </div>
          </li>
        </ul>
        <p v-if="managedCount" class="card-note">{{ t('providers.managed', { count: managedCount }) }}</p>
      </div>
    </section>

    <form v-else class="card provider-form" action="#providers" method="post" aria-labelledby="provider-form-title" @submit.prevent="save">
      <div class="card-title">
        <h2 class="card-title-left" id="provider-form-title">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M4 7h16M4 17h16"/><circle cx="8" cy="7" r="2"/><circle cx="16" cy="17" r="2"/></svg>
          {{ editingId ? t('providers.editingTitle', { id: editingId }) : t('providers.addingTitle') }}
        </h2>
        <button class="btn-outline btn-xs" type="button" :disabled="saving || deleting" @click="cancelEdit">{{ t('providers.back') }}</button>
      </div>
      <div class="card-body">
        <div v-if="formError" ref="errorSummary" class="notice notice-danger" role="alert" tabindex="-1">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
          <span>{{ formError }}</span>
        </div>

        <fieldset v-if="!editingId" class="provider-presets">
          <legend>{{ t('providers.preset.legend') }}</legend>
          <div class="provider-preset-options">
            <button v-for="preset in providerPresets" :key="preset.key" type="button" :aria-pressed="selectedPreset === preset.key" @click="applyPreset(preset.key)">{{ 'labelKey' in preset ? t(preset.labelKey) : preset.label }}</button>
          </div>
          <p class="card-note">{{ t('providers.preset.note') }}</p>
        </fieldset>

        <fieldset class="provider-section">
          <legend>{{ t('providers.connection.legend') }}</legend>
          <div class="provider-connection-grid">
            <div class="field">
              <label class="field-label" for="provider-id">{{ t('providers.field.id') }} <span aria-hidden="true">*</span></label>
              <input id="provider-id" v-model="form.id" name="provider_id" type="text" required maxlength="80" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="my-openai" :disabled="!!editingId" :aria-invalid="invalidField === 'provider-id'" @input="formError = ''; invalidField = ''" />
              <p class="card-note">{{ t('providers.field.idNote') }}</p>
            </div>
            <div class="field">
              <label class="field-label" for="provider-type">{{ t('providers.field.type') }} <span aria-hidden="true">*</span></label>
              <select id="provider-type" v-model="form.type" name="provider_type" required @change="onTypeChange">
                <option v-for="[value, label] in types" :key="value" :value="value">{{ label }}</option>
              </select>
            </div>
          </div>
          <div class="field">
            <label class="field-label" for="provider-base-url">Base URL</label>
            <input id="provider-base-url" v-model="form.baseUrl" name="base_url" type="url" inputmode="url" autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="https://api.example.com/v1" :aria-invalid="invalidField === 'provider-base-url'" @input="selectedPreset = 'custom'; formError = ''; invalidField = ''; resetDiscoverState()" />
            <p class="card-note">{{ t('providers.field.baseUrlNote') }}</p>
          </div>
          <div class="field">
            <div class="provider-key-heading">
              <label class="field-label" for="provider-api-key">API Key <span v-if="!editingId && form.type !== 'vertexai'" aria-hidden="true">*</span></label>
              <span v-if="editingId" class="provider-key-state" :data-set="form.hasApiKey">{{ t(form.hasApiKey ? 'providers.key.saved' : 'providers.key.missing') }}</span>
            </div>
            <div class="provider-key-row">
              <input id="provider-api-key" v-model="form.apiKey" name="api_key" :type="showApiKey ? 'text' : 'password'" :required="!editingId && form.type !== 'vertexai' && !form.clearApiKey" autocomplete="new-password" autocapitalize="off" spellcheck="false" :placeholder="form.clearApiKey ? t('providers.key.placeholderClear') : editingId ? t('providers.key.placeholderKeep') : 'sk-…'" :disabled="form.clearApiKey" :aria-invalid="invalidField === 'provider-api-key'" @input="formError = ''; invalidField = ''; resetDiscoverState()" />
              <button class="btn-outline btn-sm" type="button" :aria-pressed="showApiKey" :disabled="form.clearApiKey" @click="showApiKey = !showApiKey">{{ t(showApiKey ? 'providers.key.hide' : 'providers.key.show') }}</button>
            </div>
            <div v-if="editingId && form.hasApiKey" class="provider-key-actions">
              <button class="btn-outline btn-sm" type="button" :aria-pressed="form.clearApiKey" @click="form.clearApiKey = !form.clearApiKey; resetDiscoverState()">{{ t(form.clearApiKey ? 'providers.key.clearCancel' : 'providers.key.clearSaved') }}</button>
            </div>
            <p v-if="form.clearApiKey" class="provider-key-warning" role="status">{{ t('providers.key.clearWarn') }}</p>
            <p v-else class="card-note">{{ t(editingId ? 'providers.key.savedNote' : 'providers.key.newNote') }}</p>
          </div>
        </fieldset>

        <section class="provider-models" aria-labelledby="provider-models-title">
          <div class="provider-models-heading">
            <div class="provider-models-title-group">
              <h3 id="provider-models-title">{{ t('providers.models.title') }}</h3>
              <p class="card-note">{{ t('providers.models.note') }}</p>
            </div>
            <div class="provider-models-actions">
              <button
                class="btn-outline btn-sm"
                type="button"
                :disabled="discovering || saving || deleting || isVertexAi"
                :title="isVertexAi ? t('providers.discover.vertexUnsupported') : ''"
                @click="discoverModels"
              >{{ t(discovering ? 'providers.discover.fetching' : 'providers.discover.fetch') }}</button>
              <button class="btn-outline btn-sm" type="button" @click="addModel">{{ t('providers.model.add') }}</button>
            </div>
          </div>

          <p v-if="isVertexAi" class="card-note">{{ t('providers.discover.vertexNote') }}</p>

          <div v-if="discovering" class="notice notice-info" role="status">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/></svg>
            <div class="provider-discover-alert-body">
              <strong>{{ t('providers.discover.loadingTitle') }}</strong>
              <span>{{ t('providers.discover.loadingNote') }}</span>
            </div>
          </div>

          <div v-if="discoverError" class="notice notice-danger" role="alert">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><circle cx="12" cy="12" r="9"/><path d="M12 8v5m0 3h.01"/></svg>
            <div class="provider-discover-alert-body">
              <strong>{{ discoverError.label }}</strong>
              <span>{{ discoverError.message }}</span>
            </div>
            <button class="btn-outline btn-xs provider-discover-dismiss" type="button" @click="discoverError = null">{{ t('providers.discover.close') }}</button>
          </div>

          <div v-if="discoverNotice" class="notice notice-info" role="status">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M20 6 9 17l-5-5"/></svg>
            <div class="provider-discover-alert-body">
              <span>{{ discoverNotice }}</span>
            </div>
            <button class="btn-outline btn-xs provider-discover-dismiss" type="button" @click="discoverNotice = ''">{{ t('providers.discover.close') }}</button>
          </div>

          <div v-if="discoverPanelOpen && availableDiscoveredModels.length" class="provider-discover-panel" role="region" :aria-label="t('providers.discover.panelAria')">
            <div class="provider-discover-header">
              <div class="provider-discover-summary">
                <strong>{{ t('providers.discover.found', { count: availableDiscoveredModels.length }) }}</strong>
                <span class="card-note">
                  {{ t('providers.discover.selected', { count: selectedAvailableModels.length }) }}<template v-if="discoverFilteredCount"> · {{ t('providers.discover.filteredDup', { count: discoverFilteredCount }) }}</template>
                </span>
              </div>
              <div class="actions">
                <button class="btn-outline btn-xs" type="button" :disabled="selectedAvailableModels.length === availableDiscoveredModels.length" @click="selectAllDiscovered">{{ t('providers.discover.selectAll') }}</button>
                <button class="btn-outline btn-xs" type="button" :disabled="selectedAvailableModels.length === 0" @click="clearAllDiscovered">{{ t('providers.discover.clearAll') }}</button>
              </div>
            </div>

            <div class="provider-discover-list" role="group" :aria-label="t('providers.discover.listAria')">
              <label v-for="item in availableDiscoveredModels" :key="item.id" class="provider-discover-item">
                <input v-model="selectedDiscoveredIds" type="checkbox" :value="item.id" />
                <span class="provider-discover-item-text">
                  <code class="provider-discover-id">{{ item.id }}</code>
                  <span v-if="item.owned_by" class="provider-discover-owner">{{ item.owned_by }}</span>
                </span>
              </label>
            </div>

            <div class="provider-discover-footer">
              <span class="card-note">{{ t('providers.discover.addNote') }}</span>
              <div class="actions provider-discover-footer-actions">
                <button class="btn-outline btn-sm" type="button" @click="discoverPanelOpen = false">{{ t('providers.discover.collapse') }}</button>
                <button class="btn-primary btn-sm" type="button" :disabled="selectedAvailableModels.length === 0" @click="addSelectedDiscoveredModels">
                  {{ t('providers.discover.addSelected', { count: selectedAvailableModels.length }) }}
                </button>
              </div>
            </div>
          </div>

          <fieldset v-for="(model, index) in form.models" :key="model.key" class="provider-model">
            <legend>{{ t('providers.model.legend', { index: index + 1 }) }}</legend>
            <div class="provider-model-basic">
              <div class="field">
                <label class="field-label" :for="`model-${model.key}-id`">{{ t('providers.model.id') }} <span aria-hidden="true">*</span></label>
                <input :id="`model-${model.key}-id`" v-model="model.model" name="model_id" type="text" required autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="provider-model-id" />
              </div>
              <div class="field">
                <label class="field-label" :for="`model-${model.key}-context`">{{ t('providers.model.context') }} <span aria-hidden="true">*</span></label>
                <input :id="`model-${model.key}-context`" v-model="model.maxContextSize" name="max_context_size" type="text" inputmode="numeric" pattern="[0-9]+" required autocomplete="off" :aria-invalid="invalidField === `model-${model.key}-context`" />
              </div>
              <div class="field">
                <label class="field-label" :for="`model-${model.key}-name`">{{ t('providers.model.name') }}</label>
                <input :id="`model-${model.key}-name`" v-model="model.displayName" name="display_name" type="text" autocomplete="off" :placeholder="t('providers.model.namePlaceholder')" />
              </div>
              <button class="btn-outline btn-sm provider-remove-model" type="button" :disabled="form.models.length <= 1" @click="removeModel(index)">{{ t('providers.model.remove') }}</button>
            </div>

            <details class="provider-advanced" :open="model.advancedOpen" @toggle="onAdvancedToggle(model, $event)">
              <summary>{{ t('providers.model.advanced') }} <span>{{ model.capabilities.length + model.supportEfforts.length ? t('providers.model.advancedCount', { count: model.capabilities.length + model.supportEfforts.length }) : t('providers.model.advancedAuto') }}</span></summary>
              <div class="provider-advanced-body">
                <fieldset class="provider-capabilities">
                  <legend>{{ t('providers.model.capabilities') }}</legend>
                  <div class="provider-choice-grid">
                    <label v-for="[value, label, description] in capabilities" :key="value" class="provider-choice" :for="`model-${model.key}-${value}`">
                      <input :id="`model-${model.key}-${value}`" v-model="model.capabilities" type="checkbox" name="capabilities" :value="value" />
                      <span><strong>{{ label }}</strong><small>{{ description }}</small></span>
                    </label>
                  </div>
                  <p class="card-note">{{ t('providers.model.capabilitiesNote') }}</p>
                </fieldset>
                <fieldset class="provider-efforts">
                  <legend>{{ t('providers.model.efforts') }}</legend>
                  <div class="provider-effort-options">
                    <label v-for="[value, label] in efforts" :key="value" :for="`model-${model.key}-effort-${value}`">
                      <input :id="`model-${model.key}-effort-${value}`" v-model="model.supportEfforts" type="checkbox" name="support_efforts" :value="value" />
                      <span>{{ label }}</span>
                    </label>
                  </div>
                  <p class="card-note">{{ t('providers.model.effortsNote') }}</p>
                </fieldset>
              </div>
            </details>
          </fieldset>

          <div class="field provider-default-model">
            <label class="field-label" for="provider-default-model">{{ t('providers.field.defaultModel') }}</label>
            <select id="provider-default-model" v-model="form.defaultModel" name="default_model">
              <option value="">{{ t('providers.field.defaultModelFirst') }}</option>
              <option v-for="id in defaultModels" :key="id" :value="id">{{ id }}</option>
            </select>
          </div>
        </section>
      </div>

      <div v-if="confirmingDelete" class="provider-delete-confirm" role="alert">
        <div><strong>{{ t('providers.delete.confirmTitle', { id: editingId }) }}</strong><p class="card-note">{{ t('providers.delete.confirmNote') }}</p></div>
        <div class="actions">
          <button class="btn-outline btn-sm" type="button" :disabled="saving || deleting" @click="confirmingDelete = false">{{ t('providers.delete.cancel') }}</button>
          <button class="btn-danger btn-sm" type="button" :disabled="saving || deleting" @click="remove">{{ t(deleting ? 'providers.delete.deleting' : 'providers.delete.confirm') }}</button>
        </div>
      </div>
      <div class="card-actions provider-form-actions">
        <button v-if="editingId" class="btn-outline btn-sm" type="button" :disabled="saving || deleting" @click="confirmingDelete = true">{{ t('providers.delete.trigger') }}</button>
        <span class="provider-action-spacer"></span>
        <button class="btn-outline btn-sm" type="button" :disabled="saving || deleting" @click="cancelEdit">{{ t('providers.cancel') }}</button>
        <button class="btn-primary btn-sm" type="submit" :disabled="saving || deleting">{{ t(saving ? 'providers.saving' : editingId ? 'providers.save' : 'providers.create') }}</button>
      </div>
    </form>
  </div>
</template>

<style scoped>
.providers-panel { display: grid; gap: var(--sp-4); container: providers / inline-size; }
.theme-options { display: grid; gap: var(--sp-2); min-width: 0; margin: 0; padding: 0; border: 0; }
.theme-options > legend { margin-bottom: var(--sp-2); padding: 0; color: var(--text-main); font-weight: 600; }
.theme-option {
  display: flex;
  align-items: flex-start;
  gap: var(--sp-3);
  min-height: 44px;
  padding: var(--sp-3);
  border: 1px solid var(--hairline);
  border-radius: var(--r-sm);
  background: var(--token-bg);
  cursor: pointer;
}
.theme-option.is-selected { border-color: var(--primary-border); background: var(--primary-soft); }
.theme-option:focus-within { outline: 2px solid var(--primary-text); outline-offset: 2px; }
.theme-option input { width: 20px; height: 20px; min-width: 20px; min-height: 20px; margin: 2px 0 0; accent-color: var(--primary); flex: none; }
.theme-option span { display: grid; gap: 2px; min-width: 0; }
.theme-option strong { color: var(--text-main); font-weight: 600; }
.theme-option small { color: var(--text-sub); font-size: var(--fs-footnote1); line-height: 1.55; }
.provider-list { display: grid; gap: var(--sp-2); margin: 0; padding: 0; list-style: none; }
.provider-row { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-3); padding: var(--sp-3); border: 1px solid var(--hairline); border-radius: var(--r-sm); background: var(--token-bg); }
.provider-summary { display: grid; gap: 4px; min-width: 0; line-height: 1.45; }
.provider-summary strong { font-weight: 600; overflow-wrap: anywhere; }
.provider-summary code { color: var(--text-sub); font-family: var(--mono); font-size: var(--fs-caption); line-height: 1.45; overflow-wrap: anywhere; }
.provider-meta { color: var(--text-sub); font-size: var(--fs-footnote1); font-variant-numeric: tabular-nums; }
.provider-row-actions { display: flex; align-items: center; flex-wrap: wrap; gap: var(--sp-2); }
.provider-status { color: var(--text-sub); font-size: var(--fs-footnote1); font-weight: 500; }
.provider-status[data-state="connected"] { color: var(--success); }
.provider-status[data-state="error"] { color: var(--danger-text); }
.provider-form { gap: var(--sp-4); }
.provider-form .card-body { display: grid; gap: var(--sp-5); }
.provider-section, .provider-model, .provider-capabilities, .provider-efforts { min-width: 0; margin: 0; padding: 0; border: 0; }
.provider-section > legend, .provider-model > legend, .provider-capabilities > legend, .provider-efforts > legend { padding: 0; color: var(--text-main); font-weight: 600; }
.provider-section { display: grid; gap: var(--sp-4); }
.provider-section > legend { margin-bottom: var(--sp-3); font-size: var(--fs-title4); }
.provider-connection-grid { display: grid; gap: var(--sp-4); }
.provider-form .field { width: 100%; }
.provider-form input, .provider-form select { min-height: 44px; font-family: inherit; font-size: var(--fs-subtitle); }
@media (max-width: 768px) {
  .provider-form input, .provider-form select { font-size: var(--fs-title4); }
}
.provider-form input[type="checkbox"] { min-height: 20px; min-width: 20px; width: 20px; height: 20px; margin: 2px 0 0; accent-color: var(--primary); flex: none; }
.provider-form input:focus-visible, .provider-form select:focus-visible, .provider-form summary:focus-visible { outline: 2px solid var(--primary-text); outline-offset: 2px; }
.provider-key-row { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--sp-2); align-items: start; }
.provider-presets { min-width: 0; margin: 0; padding: 0; border: 0; }
.provider-presets > legend { margin-bottom: var(--sp-2); color: var(--text-main); font-size: var(--fs-title4); font-weight: 650; }
.provider-preset-options { display: flex; flex-wrap: wrap; gap: var(--sp-2); margin-bottom: var(--sp-2); }
.provider-preset-options button { min-height: 36px; padding: 6px 12px; border: 1px solid var(--hairline); border-radius: var(--r-full); background: var(--token-bg); color: var(--text-sub); cursor: pointer; }
.provider-preset-options button[aria-pressed="true"] { border-color: var(--primary-border); background: var(--primary-soft); color: var(--primary-text); font-weight: 600; }
.provider-key-heading { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-2); }
.provider-key-state { display: inline-flex; align-items: center; min-height: 24px; padding: 2px 8px; border-radius: var(--r-full); background: var(--token-bg); color: var(--text-sub); font-size: var(--fs-caption); }
.provider-key-state[data-set="true"] { background: var(--success-bg); color: var(--success); }
.provider-key-actions { display: flex; flex-wrap: wrap; gap: var(--sp-2); }
.provider-key-warning { margin: 0; color: var(--warning); font-size: var(--fs-footnote1); }
.provider-models { display: grid; gap: var(--sp-4); min-width: 0; }
.provider-models-heading { display: flex; align-items: flex-start; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-3); }
.provider-models-title-group { min-width: 0; flex: 1 1 14rem; }
.provider-models-heading h3 { margin: 0 0 var(--sp-1); font-size: var(--fs-title4); }
.provider-models-actions { display: flex; flex-wrap: wrap; gap: var(--sp-2); align-items: center; }
.provider-discover-alert-body { display: grid; gap: 2px; min-width: 0; flex: 1; }
.provider-discover-dismiss { flex: none; margin-left: auto; }
.provider-discover-panel { display: grid; gap: var(--sp-3); min-width: 0; padding: var(--sp-3); border: 1px solid var(--hairline); border-radius: var(--r-sm); background: var(--token-bg); }
.provider-discover-header { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-2); }
.provider-discover-summary { display: grid; gap: 2px; min-width: 0; }
.provider-discover-summary strong { font-size: var(--fs-subtitle); font-weight: 600; color: var(--text-main); }
.provider-discover-list { display: grid; gap: var(--sp-1); max-height: 16rem; overflow-y: auto; overscroll-behavior: contain; padding: var(--sp-1); border: 1px solid var(--hairline); border-radius: var(--r-xs); background: var(--card-bg); }
.provider-discover-item { display: flex; align-items: flex-start; gap: var(--sp-2); min-height: 44px; min-width: 0; padding: var(--sp-2); border-radius: var(--r-xs); cursor: pointer; }
.provider-discover-item:hover { background: var(--card-hover); }
.provider-discover-item-text { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px var(--sp-2); min-width: 0; flex: 1; }
.provider-discover-id { font-family: var(--mono); font-size: var(--fs-footnote1); line-height: 1.45; color: var(--text-main); overflow-wrap: anywhere; }
.provider-discover-owner { font-size: var(--fs-caption); color: var(--text-sub); overflow-wrap: anywhere; }
.provider-discover-footer { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-2) var(--sp-3); }
.provider-discover-footer-actions { margin-left: auto; }
.provider-model { padding: var(--sp-4); border: 1px solid var(--hairline); border-radius: var(--r-sm); background: var(--token-bg); }
.provider-model > legend { padding-inline: var(--sp-2); }
.provider-model-basic { display: grid; gap: var(--sp-3); }
.provider-remove-model { justify-self: start; }
.provider-advanced { margin-top: var(--sp-4); border-top: 1px solid var(--divider); }
.provider-advanced > summary { min-height: 44px; padding-block: var(--sp-3); color: var(--primary-text); font-weight: 600; cursor: pointer; }
.provider-advanced > summary span { margin-left: var(--sp-2); color: var(--text-sub); font-size: var(--fs-caption); font-weight: 400; }
.provider-advanced-body { display: grid; gap: var(--sp-4); }
.provider-choice-grid { display: grid; gap: var(--sp-2); margin-block: var(--sp-3); }
.provider-choice { display: flex; align-items: flex-start; gap: var(--sp-3); min-height: 44px; padding: var(--sp-2); border-radius: var(--r-xs); cursor: pointer; }
.provider-choice:hover { background: var(--card-hover); }
.provider-choice span { display: grid; gap: 2px; }
.provider-choice strong { font-size: var(--fs-subtitle); font-weight: 500; }
.provider-choice small { color: var(--text-sub); font-size: var(--fs-caption); line-height: 1.55; }
.provider-effort-options { display: flex; flex-wrap: wrap; gap: var(--sp-2); margin-block: var(--sp-3); }
.provider-effort-options label { display: inline-flex; align-items: center; gap: var(--sp-2); min-height: 44px; padding: var(--sp-2) var(--sp-3); border: 1px solid var(--hairline); border-radius: var(--r-full); cursor: pointer; }
.provider-effort-options label:has(input:checked) { border-color: var(--primary-border); background: var(--primary-soft); color: var(--primary-text); }
.provider-default-model { max-width: 34rem; }
.provider-delete-confirm { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: var(--sp-3); padding: var(--sp-3); border: 1px solid var(--danger-border); border-radius: var(--r-sm); background: var(--danger-bg); }
.provider-action-spacer { flex: 1; }
.provider-form-actions { flex-wrap: wrap; }
.btn-danger:hover:not(:disabled) { background: var(--danger-fill-hover, var(--danger)); border-color: var(--danger-fill-hover, var(--danger)); }
@container providers (inline-size > 44rem) {
  .provider-connection-grid { grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); }
  .provider-model-basic { grid-template-columns: minmax(0, 1.3fr) minmax(0, .8fr); }
  .provider-model-basic .field:nth-child(3) { grid-column: 1; }
  .provider-remove-model { grid-column: 2; justify-self: end; align-self: end; }
  .provider-choice-grid { grid-template-columns: repeat(2, minmax(0, 1fr)); }
}
@media (pointer: coarse) {
  .provider-form input, .provider-form select { min-height: 48px; }
  .provider-form input[type="checkbox"] { min-height: 24px; min-width: 24px; width: 24px; height: 24px; }
}
@media (max-width: 768px) {
  .providers-panel { gap: 10px; }
  .theme-options { grid-template-columns: repeat(3, minmax(0, 1fr)); }
  .theme-options-two { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  .theme-options > legend, .theme-option small { position: absolute; width: 1px; height: 1px; clip-path: inset(50%); overflow: hidden; }
  .theme-option { position: relative; align-items: center; justify-content: center; text-align: center; }
  .theme-option strong { color: inherit; font-weight: inherit; }
  .theme-option input { position: absolute; inset: 0; width: 100%; height: 100%; margin: 0; opacity: 0; cursor: pointer; }
  .theme-option:has(input:focus:not(:focus-visible)) { outline: none; }
  .provider-empty > svg, .provider-empty > button { display: none; }
  .provider-form .card-body, .provider-section, .provider-connection-grid, .provider-models, .provider-advanced-body { gap: var(--sp-3); }
  .provider-row, .provider-form .field { gap: 6px; }
  .provider-form input, .provider-form select { min-height: 44px; }
}
@media (forced-colors: active) {
  .theme-option.is-selected { outline: 2px solid Highlight; }
}
@media (max-width: 480px) {
  .provider-model { padding: var(--sp-3); }
  .provider-models-actions { width: 100%; }
  .provider-models-actions > button { flex: 1 1 auto; }
  .provider-discover-panel { padding: var(--sp-2); }
  .provider-discover-footer-actions { width: 100%; margin-left: 0; }
  .provider-discover-footer-actions > button { flex: 1 1 auto; }
  .provider-form-actions .provider-action-spacer { display: none; }
  .provider-form-actions > button { flex: 1 1 auto; }
}
@media (prefers-reduced-motion: reduce) {
  .provider-form *, .providers-panel * { scroll-behavior: auto !important; transition: none !important; }
}
</style>
