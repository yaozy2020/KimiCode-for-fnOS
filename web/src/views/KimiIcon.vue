<script setup lang="ts">
// 官方 Kimi Code 桌面图标（apps/desktop/build/icon.png，Kimi 2.8.1 锁定源），
// 复制为公共静态资源 kimi-icon.png，四角透明。
withDefaults(defineProps<{ size?: number }>(), { size: 28 })
const src = `${import.meta.env.BASE_URL}kimi-icon.png`
</script>

<template>
  <img
    class="kimi-icon"
    :src="src"
    alt=""
    aria-hidden="true"
    draggable="false"
    :style="{ width: `${size}px`, height: `${size}px` }"
  />
</template>
