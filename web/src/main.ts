import { createApp } from 'vue'
import App from './App.vue'
import './qwenpaw.css'
import './miuix.css'
import './kimi.css'

// 布局来自 QwenPaw 复制层；品牌色/表面/文字/状态色由 kimi.css 末尾的
// 官方 Kimi UI 令牌（packages/app-ui，Kimi 2.8.1 锁定源）覆盖。
// data-ui-style 固定 miuix；data-theme 跟随系统偏好并同步 theme-color。
const root = document.documentElement
root.dataset.uiStyle = 'miuix'
const themeMeta = document.querySelector('meta[name="theme-color"]')
const systemDark = window.matchMedia('(prefers-color-scheme: dark)')
function applyTheme(matches: boolean): void {
  root.dataset.theme = matches ? 'dark' : 'light'
  themeMeta?.setAttribute('content', matches ? '#121212' : '#f5f5f5')
}
applyTheme(systemDark.matches)
systemDark.addEventListener('change', event => applyTheme(event.matches))

createApp(App).mount('#consoleRoot')
