<script setup lang="ts">
import { copyText } from 'fnos-console-ui/clipboard'
import { computed, onBeforeUnmount, ref } from 'vue'
import type { Status } from '../api'
import { t, type MessageKey } from '../i18n'

const props = defineProps<{
  appVersion: string
  status: Status | null
}>()

const feedbackGroup = '464279226'
const faqItems: readonly { q: MessageKey; a: MessageKey }[] = [
  { q: 'about.faq1.q', a: 'about.faq1.a' },
  { q: 'about.faq2.q', a: 'about.faq2.a' },
  { q: 'about.faq3.q', a: 'about.faq3.a' },
  { q: 'about.faq4.q', a: 'about.faq4.a' },
]

const dialog = ref<HTMLDialogElement>()
const groupNumber = ref<HTMLElement>()
const copyStatus = ref<'about.groupCopied' | 'about.copyFailed' | null>(null)
let copyAttempt = 0
let resetTimer: ReturnType<typeof setTimeout> | undefined

const workbenchLabel = computed(() => {
  const source = props.status?.web_source
  if (source === 'npm') return t('overview.webNpm', { version: props.status?.kimi_version ?? '' })
  if (source === 'native') return t('overview.webNative')
  if (source === 'compatibility') return t('overview.webCompat')
  return t('overview.notInstalled')
})

function resetCopy() {
  copyAttempt++
  clearTimeout(resetTimer)
  copyStatus.value = null
}
onBeforeUnmount(resetCopy)

function copySelectionFallback() {
  const selection = window.getSelection()
  if (!selection || !groupNumber.value) return false
  try {
    selection.selectAllChildren(groupNumber.value)
    const copied = document.execCommand('copy')
    selection.removeAllRanges()
    return copied
  } catch {
    return false
  }
}

async function copyGroup() {
  resetCopy()
  const attempt = copyAttempt
  const result = await copyText(feedbackGroup)
  if (attempt !== copyAttempt || !dialog.value?.open) return
  if (result.status === 'copied' || copySelectionFallback()) {
    copyStatus.value = 'about.groupCopied'
    resetTimer = setTimeout(resetCopy, 3000)
  } else {
    copyStatus.value = 'about.copyFailed'
  }
}

function open() {
  if (!dialog.value?.open) dialog.value?.showModal()
}
function close() {
  dialog.value?.close()
}
defineExpose({ open, close })
</script>

<template>
  <dialog id="aboutDialog" ref="dialog" class="about-dialog" aria-labelledby="aboutTitle" @close="resetCopy">
    <div class="about-header">
      <div class="about-title-row">
        <div class="about-title-group">
          <h2 id="aboutTitle">{{ t('about.title') }}</h2>
          <span v-if="appVersion" class="about-version">{{ t('about.versionBadge', { version: appVersion }) }}</span>
        </div>
        <button type="button" class="btn-outline icon-button about-close-btn" :title="t('about.close')" :aria-label="t('about.close')" @click="close">
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
            <path d="M18 6 6 18M6 6l12 12" />
          </svg>
        </button>
      </div>
      <p>{{ t('about.summary') }}</p>
    </div>

    <div class="about-runtime">
      <div class="info-row">
        <span class="info-label">{{ t('overview.versionCard') }}</span>
        <strong class="info-val">{{ status?.kimi_version || t('overview.notInstalled') }}</strong>
      </div>
      <div class="info-row">
        <span class="info-label">{{ t('overview.workbenchPage') }}</span>
        <span class="info-val is-text">{{ workbenchLabel }}</span>
      </div>
    </div>

    <div class="about-links" :aria-label="t('about.linksAria')">
      <a href="https://github.com/MoonshotAI/kimi-code" target="_blank" rel="noopener noreferrer">
        <strong>{{ t('about.upstreamTitle') }}<span class="sr-only">{{ t('link.newWindow') }}</span></strong>
        <span>github.com/MoonshotAI/kimi-code</span>
      </a>
      <a href="https://github.com/yaozy2020/KimiCode-for-fnOS" target="_blank" rel="noopener noreferrer">
        <strong>{{ t('about.wrapperTitle') }}<span class="sr-only">{{ t('link.newWindow') }}</span></strong>
        <span>github.com/yaozy2020/KimiCode-for-fnOS</span>
      </a>
    </div>

    <section class="faq" aria-labelledby="aboutFaqTitle">
      <h3 id="aboutFaqTitle">{{ t('about.faqTitle') }}</h3>
      <div class="feedback-group">
        {{ t('about.feedbackGroup') }}<span>
          <strong ref="groupNumber">{{ feedbackGroup }}</strong>
          <button type="button" class="copy-group" :class="{ copied: copyStatus === 'about.groupCopied' }"
            :title="t('about.copyGroup')" :aria-label="t('about.copyGroup')" @click="copyGroup">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path v-if="copyStatus === 'about.groupCopied'" d="m4 12 5 5L20 6" />
              <g v-else>
                <rect x="8" y="8" width="13" height="13" rx="2" />
                <path d="M5 16a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2" />
              </g>
            </svg>
          </button>
        </span>
      </div>
      <p role="status" class="feedback-copy-status" :class="{ failed: copyStatus === 'about.copyFailed' }">{{ copyStatus ? t(copyStatus) : '' }}</p>
      <details v-for="item in faqItems" :key="item.q">
        <summary>{{ t(item.q) }}</summary>
        <p>{{ t(item.a) }}</p>
      </details>
    </section>

    <form method="dialog" class="about-actions">
      <button type="submit" class="btn-primary" autofocus>{{ t('about.close') }}</button>
    </form>
  </dialog>
</template>
