<script setup lang="ts">
import { t } from '../i18n'
withDefaults(defineProps<{
  href: string
  variant?: 'primary' | 'outline'
  newWindow?: boolean
}>(), {
  variant: 'outline',
  newWindow: false,
})
</script>

<template>
  <a
    class="btn btn-sm"
    :class="variant === 'primary' ? 'btn-primary' : 'btn-outline'"
    :href="href"
    :target="newWindow ? '_blank' : undefined"
    :rel="newWindow ? 'noopener noreferrer' : undefined"
  >
    <slot />
    <span v-if="newWindow" class="sr-only">{{ t('link.newWindow') }}</span>
  </a>
</template>
