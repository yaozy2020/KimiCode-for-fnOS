<script setup lang="ts">
// Adapted from QwenPaw-for-fnOS, 0b2e865f (Apache-2.0).
import { computed } from 'vue';
import { MxSectionNav, MxSectionNavIcon, type SectionNavItem } from 'fnos-console-ui';
import { isPlainNavigationClick } from 'fnos-console-ui/navigation';
import KimiIcon from './KimiIcon.vue';
import { t, type MessageKey } from '../i18n';
const sections = ['overview', 'configuration', 'authorization', 'providers', 'logs'] as const;
type Section = (typeof sections)[number];
const sectionOrder = sections;
const labelKey = (id: Section, short: boolean): MessageKey =>
  `nav.${id}${short ? 'Short' : ''}` as MessageKey;
defineProps<{ active: string }>();
const emit = defineEmits<{ navigate: [section: Section] }>();
const items = computed<readonly SectionNavItem[]>(() =>
  sectionOrder.map((id) => ({
    id,
    href: `#${id}`,
    label: t(labelKey(id, false)),
    shortLabel: t(labelKey(id, true)),
    icon: id === 'providers' ? undefined : (id as NonNullable<SectionNavItem['icon']>),
  })),
);
function onSelect(id: string, event: MouseEvent) {
  const section = sectionOrder.find((entry) => entry === id) as Section | undefined;
  if (!section || !isPlainNavigationClick(event)) return;
  event.preventDefault();
  emit('navigate', section);
}
</script>

<template>
  <MxSectionNav :items="items" :active="active" :nav-label="t('nav.ariaLabel')" @select="onSelect">
    <template #brand>
      <span class="rail-brand-icon" aria-hidden="true">
        <KimiIcon :size="46" />
      </span>
      <span class="rail-brand-name">Kimi Code</span>
    </template>
    <template #icon="{ item }">
      <MxSectionNavIcon v-if="item.icon" :icon="item.icon" />
      <svg v-else viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="3" width="18" height="6" rx="1.5" /><rect x="3" y="15" width="18" height="6" rx="1.5" /><path d="M7 6h.01M7 18h.01M12 9v6" /></svg>
    </template>
  </MxSectionNav>
</template>
