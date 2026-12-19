import { createApp } from 'vue'
import App from './App.vue'
import { startTheme } from './theme'
import { syncDocumentLocale } from './i18n'
import './qwenpaw.css'
import './miuix.css'
import './kimi.css'
// 共享层提供骨架、几何 token 与两套风格层。
// base.css 必须最先加载：它定义几何 token 与中性结构，两套风格层在其上覆盖。
import 'fnos-console-ui/css/base.css'
import 'fnos-console-ui/css/fnos.css'
import 'fnos-console-ui/css/miuix.css'

// 布局来自 QwenPaw 复制层；品牌色/表面/文字/状态色由 kimi.css 末尾的
// 官方 Kimi UI 令牌（packages/app-ui，Kimi 2.8.1 锁定源）覆盖。
syncDocumentLocale()
startTheme()
const callback = new URLSearchParams(location.search)
const state = callback.get('state')
if (window.opener && state?.startsWith('workspace-') && ['pickSharedFile', 'authorizeSharedFile'].includes(callback.get('method') ?? '')) {
  // The calling workbench verifies the popup, origin and one-time state.
  history.replaceState(null, '', location.pathname)
  window.opener.postMessage({
    type: 'fnos-workspace-picker', state, method: callback.get('method'), appName: callback.get('appName'),
    status: callback.get('status'), error: callback.get('error'), path: callback.get('path'),
  }, location.origin)
} else {
  createApp(App).mount('#consoleRoot')
}
