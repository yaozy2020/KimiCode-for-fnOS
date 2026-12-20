import { createApp } from 'vue'
import App from './App.vue'
import { startTheme } from './theme'
import { syncDocumentLocale } from './i18n'
// 样式分三层：消费方本地差异、共享层骨架与两套风格层、消费方主题配色。
//
// 顺序由两条约束共同决定：
//   1. 共享层收编了 .card-title / .btn-sm / .btn-xs 等消费方共用的类，
//      本地层必须排在共享层之后，否则这些类的取值会被共享层盖掉，
//      KimiCode 改造前的观感就变了。
//   2. 主题层最后：它提供颜色 token 与组件几何 token，用双属性选择器
//      提权到 (0,3,1)，压过共享层风格层 (0,2,1) 的几何块。
//
// 抽取本地层时，参照的是改造前钉住的共享层版本 —— 只有原本被共享层
// 压住的声明才算死规则，其余都要保留。
import './styles/local.css'
import 'fnos-console-ui/css/base.css'
import 'fnos-console-ui/css/fnos.css'
import 'fnos-console-ui/css/miuix.css'
import './styles/theme.css'

// 品牌色/表面/文字/状态色由 styles/theme.css 的官方 Kimi UI 令牌
// （packages/app-ui，Kimi 2.8.1 锁定源）提供。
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
