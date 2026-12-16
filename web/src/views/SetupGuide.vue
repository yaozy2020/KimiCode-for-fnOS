<script setup lang="ts">
import { computed } from 'vue'
import type { SetupStep } from '../setup'

type SetupView = 'engines' | 'project' | 'overview'

const props = defineProps<{ step: SetupStep; activeView: SetupView; serviceRunning: boolean; workspaceAvailable: boolean }>()
const emit = defineEmits<{ continue: [view: SetupView] }>()
const steps = [
  { title: '安装服务版本', summary: '官方版本', description: '下载官方稳定版本并完成本地校验，再点击「启用此版本」；下载不会自动启用。', target: 'engines' as const },
  { title: '新增工作区', summary: '目录授权', description: '授权一个 NAS 项目目录；原有目录和文件不会被移动或复制。', target: 'project' as const },
  { title: '启动并使用', summary: '进入工作台', description: '启动 Kimi 服务后即可进入工作台，账号可稍后再登录。', target: 'overview' as const },
] as const
const currentStep = computed(() => steps[props.step])
const target = computed(() => currentStep.value.target)
const actionLabel = computed(() => {
  if (props.step === 1) return '继续项目授权'
  if (props.step === 2) return props.serviceRunning || !props.workspaceAvailable ? '查看服务状态' : '前往启动服务'
  return '安装服务版本'
})
const description = computed(() => {
  if (props.step === 2 && !props.workspaceAvailable) return '工作台暂不可用，请查看服务状态与下方提示。'
  return currentStep.value.description
})
</script>

<template>
  <section class="setup-guide" aria-labelledby="setup-guide-title">
    <div class="setup-guide-head">
      <div>
        <p class="setup-kicker">快速设置</p>
        <h2 id="setup-guide-title">完成 Kimi Code 设置</h2>
      </div>
      <span class="setup-count">第 {{ step + 1 }} 步，共 3 步</span>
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
  font-size: var(--fs-xs);
  font-weight: 600;
}
.setup-guide h2 {
  margin: 0;
  color: var(--text-main);
  font-size: var(--fs-xl);
  font-weight: 650;
  line-height: 1.4;
  text-wrap: balance;
}
.setup-count {
  color: var(--text-sub);
  font-size: var(--fs-sm);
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
  font-size: var(--fs-sm);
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
.setup-step-copy strong { font-size: var(--fs-md); font-weight: 600; }
.setup-step-copy small { color: var(--text-muted); font-size: var(--fs-xs); }
.setup-guide-footer {
  padding-top: 14px;
  border-top: 1px solid var(--divider);
}
.setup-guide-footer p {
  flex: 1 1 320px;
  margin: 0;
  color: var(--text-sub);
  font-size: var(--fs-sm);
  line-height: 1.6;
  text-wrap: pretty;
}
.setup-guide-footer button { flex: none; }
@media (max-width: 768px) {
  .setup-guide { padding: var(--miuix-card-padding-block) var(--miuix-card-padding-inline); border-color: transparent; }
  .setup-guide-head { gap: var(--sp-1); }
  .setup-kicker, .setup-step-copy small { display: none; }
  .setup-guide h2 { font-size: var(--fs-lg); }
  .setup-count { font-size: var(--fs-xs); }
  .setup-steps { margin-block: var(--sp-2); gap: var(--sp-1); }
  .setup-steps li { min-height: 0; flex-direction: column; gap: var(--sp-1); padding: 6px 0; border-radius: var(--r-xs); text-align: center; }
  .setup-marker { width: 20px; height: 20px; font-size: var(--fs-xs); }
  .setup-step-copy strong { font-size: var(--fs-xs); line-height: 1.4; }
  .setup-guide-footer { padding-top: 0; border: 0; gap: 6px; }
  .setup-guide-footer p { flex-basis: 100%; line-height: 1.5; }
  .setup-guide-footer button { width: 100%; }
}
</style>
