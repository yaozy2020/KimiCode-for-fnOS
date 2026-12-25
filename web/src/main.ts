import { createApp } from 'vue'
import App from './App.vue'
import { startTheme } from './theme'
import { syncDocumentLocale } from './i18n'
// 样式顺序：本地结构差异 → 共享骨架与风格层 → 主题 token → 飞牛专属壳层规则。
// theme.css 的颜色与几何 token 提权到 (0,3,1)；fnos.css 最后加载，
// 清理 local.css 遗留的浮卡侧栏、四列底栏和暖橙局部覆盖，不影响 Miuix。
import './styles/local.css'
import 'fnos-console-ui/css/base.css'
import 'fnos-console-ui/css/fnos.css'
import 'fnos-console-ui/css/miuix.css'
import './styles/theme.css'
import './styles/fnos.css'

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
