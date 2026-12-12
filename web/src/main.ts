import { createApp } from 'vue'
import App from './App.vue'
import { startTheme } from './theme'
import './qwenpaw.css'
import './miuix.css'
import './kimi.css'

// 布局来自 QwenPaw 复制层；品牌色/表面/文字/状态色由 kimi.css 末尾的
// 官方 Kimi UI 令牌（packages/app-ui，Kimi 2.8.1 锁定源）覆盖。
startTheme()
createApp(App).mount('#consoleRoot')
