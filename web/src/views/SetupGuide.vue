<script setup lang="ts">
import { computed } from 'vue'
import type { SetupStep } from '../setup'
import { t, type MessageKey } from '../i18n'

type SetupView = 'engines' | 'project' | 'overview'

const props = defineProps<{ step: SetupStep; activeView: SetupView; serviceRunning: boolean; workspaceAvailable: boolean }>()
const emit = defineEmits<{ continue: [view: SetupView] }>()
// 按 SetupStep（0 | 1 | 2）建固定键对象：数组索引在 noUncheckedIndexedAccess 下会带
// undefined，用字面量键让编译器确认索引不会越界。
const stepAt = (index: SetupStep) => {
  const target = (['engines', 'project', 'overview'] as const)[index]
  return {
    target,
    title: t(`setup.step.${target}.title` as MessageKey),
    summary: t(`setup.step.${target}.summary` as MessageKey),
    description: t(`setup.step.${target}.description` as MessageKey),
  }
}
const steps = computed(() => ([0, 1, 2] as const).map((index) => stepAt(index)))
const currentStep = computed(() => stepAt(props.step))
const target = computed(() => currentStep.value.target)
const actionLabel = computed(() => {
  if (props.step === 1) return t('setup.action.continueProject')
  if (props.step === 2) return t(props.serviceRunning || !props.workspaceAvailable ? 'setup.action.viewService' : 'setup.action.startService')
  return t('setup.action.install')
})
const description = computed(() => {
  if (props.step === 2 && !props.workspaceAvailable) return t('setup.unavailable')
  return currentStep.value.description
})
</script>

<template>
  <section class="setup-guide" aria-labelledby="setup-guide-title">
    <div class="setup-guide-head">
      <div>
        <p class="setup-kicker">{{ t('setup.kicker') }}</p>
        <h2 id="setup-guide-title">{{ t('setup.title') }}</h2>
      </div>
      <span class="setup-count">{{ t('setup.count', { current: step + 1, total: steps.length }) }}</span>
    </div>
    <ol class="setup-steps">
      <li
        v-for="(item, index) in steps"
        :key="item.target"
        :class="{ 'is-done': index < step, 'is-current': index === step }"
        :aria-current="index === step ? 'step' : undefined"
      >
        <span class="setup-marker" aria-hidden="true">
          <svg v-if="index < step" viewBox="0 0 24 24"><path d="m6 12 4 4 8-9" /></svg>
          <template v-else>{{ index + 1 }}</template>
        </span>
        <span class="setup-step-copy">
          <strong>{{ item.title }}</strong>
          <small>{{ item.summary }}</small>
        </span>
      </li>
    </ol>
    <div class="setup-guide-footer">
      <p>{{ description }}</p>
      <button v-if="activeView !== target" class="btn-primary btn-sm" type="button" @click="emit('continue', target)">
        {{ actionLabel }}
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m9 5 7 7-7 7" /></svg>
      </button>
    </div>
  </section>
</template>

<style scoped>
.setup-guide {
  min-width: 0;
  padding: 20px 22px;
  border: 1px solid var(--hairline);
  border-radius: var(--miuix-card-radius, 20px);
  background: var(--card-bg);
  box-shadow: var(--card-shadow);
}
.setup-guide-head,
.setup-guide-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 8px 16px;
}
.setup-kicker {
  margin: 0 0 2px;
  color: var(--primary-text);
  font-size: var(--fs-caption);
  font-weight: 600;
}
.setup-guide h2 {
  margin: 0;
  color: var(--text-main);
  font-size: var(--fs-title3);
  font-weight: 650;
  line-height: 1.4;
  text-wrap: balance;
}
.setup-count {
  color: var(--text-sub);
  font-size: var(--fs-footnote1);
  font-variant-numeric: tabular-nums;
}
.setup-steps {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
  margin: 16px 0;
  padding: 0;
  list-style: none;
}
.setup-steps li {
  display: flex;
  align-items: center;
  min-width: 0;
  min-height: 60px;
  gap: 10px;
  padding: 10px 12px;
  border-radius: 14px;
  color: var(--text-sub);
}
.setup-steps li.is-current {
  background: var(--primary-soft);
  color: var(--primary-text);
}
.setup-steps li.is-done { color: var(--text-main); }
.setup-marker {
  display: grid;
  place-items: center;
  flex: none;
  width: 28px;
  height: 28px;
  border: 1px solid var(--hairline);
  border-radius: 50%;
  background: var(--token-bg);
  color: var(--text-sub);
  font-size: var(--fs-footnote1);
  font-weight: 650;
}
.is-current .setup-marker {
  border-color: var(--primary);
  background: var(--primary);
  color: #fff;
}
.is-done .setup-marker {
  border-color: transparent;
  background: var(--success-bg);
  color: var(--success);
}
.setup-marker svg,
.setup-guide-footer button svg {
  width: 16px;
  height: 16px;
  fill: none;
  stroke: currentColor;
  stroke-width: 2;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.setup-step-copy { display: grid; min-width: 0; gap: 1px; }
.setup-step-copy strong { font-size: var(--fs-subtitle); font-weight: 600; }
.setup-step-copy small { color: var(--text-muted); font-size: var(--fs-caption); }
.setup-guide-footer {
  padding-top: 14px;
  border-top: 1px solid var(--divider);
}
.setup-guide-footer p {
  flex: 1 1 320px;
  margin: 0;
  color: var(--text-sub);
  font-size: var(--fs-footnote1);
  line-height: 1.6;
  text-wrap: pretty;
}
.setup-guide-footer button { flex: none; }
@media (max-width: 768px) {
  .setup-guide { padding: var(--miuix-card-padding-block) var(--miuix-card-padding-inline); border-color: transparent; }
  .setup-guide-head { gap: var(--sp-1); }
  .setup-kicker, .setup-step-copy small { display: none; }
  .setup-guide h2 { font-size: var(--fs-title4); }
  .setup-count { font-size: var(--fs-caption); }
  .setup-steps { margin-block: var(--sp-2); gap: var(--sp-1); }
  .setup-steps li { min-height: 0; flex-direction: column; gap: var(--sp-1); padding: 6px 0; border-radius: var(--r-xs); text-align: center; }
  .setup-marker { width: 20px; height: 20px; font-size: var(--fs-caption); }
  .setup-step-copy strong { font-size: var(--fs-caption); line-height: 1.4; }
  .setup-guide-footer { padding-top: 0; border: 0; gap: 6px; }
  .setup-guide-footer p { flex-basis: 100%; line-height: 1.5; }
  .setup-guide-footer button { width: 100%; }
}
</style>
