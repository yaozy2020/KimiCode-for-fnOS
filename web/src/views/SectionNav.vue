<script setup lang="ts">
// Adapted from QwenPaw-for-fnOS, 0b2e865f (Apache-2.0).
import KimiIcon from './KimiIcon.vue';
const labels = { overview: '服务概览', configuration: '服务版本', authorization: '项目授权', providers: '高级配置', logs: '管理日志' } as const;
const mobileLabels = { overview: '概览', configuration: '版本', authorization: '授权', providers: '高级', logs: '日志' } as const;
type Section = keyof typeof labels;
const sectionOrder = Object.keys(labels) as Section[];
defineProps<{ active: string }>();
const emit = defineEmits<{ navigate: [section: Section] }>();
function navigate(event: MouseEvent, section: Section) {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  event.preventDefault();
  emit('navigate', section);
}
</script>

<template>
  <nav id="mobileSectionNav" class="section-nav" aria-label="应用管理">
    <div class="rail-brand">
      <span class="rail-brand-icon" aria-hidden="true">
        <KimiIcon :size="46" />
      </span>
      <span class="rail-brand-name">Kimi Code</span>
    </div>
    <a v-for="id in sectionOrder" :key="id" :href="`#${id}`" :data-section="id" :aria-label="labels[id]" :aria-current="active === id ? 'page' : undefined" @click="navigate($event, id)">
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <template v-if="id === 'overview'"><rect x="3" y="3" width="7" height="7" rx="1.5"/><rect x="14" y="3" width="7" height="7" rx="1.5"/><rect x="3" y="14" width="7" height="7" rx="1.5"/><rect x="14" y="14" width="7" height="7" rx="1.5"/></template>
        <template v-else-if="id === 'configuration'"><path d="M4 7h5m4 0h7M4 17h10m4 0h2"/><circle cx="11" cy="7" r="2"/><circle cx="16" cy="17" r="2"/></template>
        <template v-else-if="id === 'providers'"><rect x="3" y="3" width="18" height="6" rx="1.5"/><rect x="3" y="15" width="18" height="6" rx="1.5"/><path d="M7 6h.01M7 18h.01M12 9v6"/></template>
        <template v-else-if="id === 'authorization'"><path d="m12 3 8 3v6c0 4-4 7.5-8 9-4-1.5-8-5-8-9V6z"/><path d="m8.5 12 2.5 2.5 4.5-5"/></template>
        <template v-else><rect x="4" y="3" width="16" height="18" rx="2"/><path d="M8 8h8M8 12h8m-8 4h5"/></template>
      </svg>
      <span class="desktop-nav-label">{{ labels[id] }}</span>
      <span class="mobile-nav-label">{{ mobileLabels[id] }}</span>
    </a>
  </nav>
</template>
