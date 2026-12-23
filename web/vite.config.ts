import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// 配置文件由 Node 直接加载，不经过 Vite 的 import.meta.env 注入，
// 这里用最小的本地声明读取环境变量，避免为整个项目引入 @types/node。
declare const process: { env: Record<string, string | undefined> }

// 与共享层 package.json 的 exports 保持一致；用正则精确匹配，
// 避免前缀匹配把 fnos-console-ui/css/*.css 一并改写。
const sharedEntries: Array<[RegExp, string]> = [
  [/^fnos-console-ui\/theme$/, 'src/theme.ts'],
  [/^fnos-console-ui\/i18n$/, 'src/i18n.ts'],
  [/^fnos-console-ui\/navigation$/, 'src/navigation.ts'],
  [/^fnos-console-ui\/clipboard$/, 'src/clipboard.ts'],
  [/^fnos-console-ui\/css\/(.+)$/, 'css/$1'],
  [/^fnos-console-ui$/, 'src/index.ts'],
]

export default defineConfig(() => {
  // 共享层开发态指向本地工作区，避免每次改共享层都要发 tarball。
  // 仅在 KIMICODE_SHARED_LAYER_LOCAL=1 时启用；发布构建不设该变量，
  // 走 package.json 里钉住的 tarball 版本，保证产物可复现。
  const useLocalShared = process.env.KIMICODE_SHARED_LAYER_LOCAL === '1'
  // 共享层工作区与本项目同在 /vol2/1000/下载 下，相邻两级。
  // import.meta.url 的 pathname 会把非 ASCII 段做 URL 编码（如「下载」），
  // 这里解码回真实路径。
  const localShared = decodeURIComponent(
    new URL('../../fnos-console-ui-work', import.meta.url).pathname,
  )

  return {
    base: '/app/kimicode/',
    plugins: [vue()],
    resolve: {
      alias: useLocalShared
        ? sharedEntries.map(([find, target]) => ({
            find,
            replacement: `${localShared}/${target}`,
          }))
        : [],
    },
  }
})
