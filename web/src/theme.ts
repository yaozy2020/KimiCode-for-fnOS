import { readonly, ref } from 'vue'
import { createTheme, type UiStyle } from 'fnos-console-ui/theme'

/**
 * 管理页主题与风格。
 *
 * 深浅色逻辑由 fnos-console-ui/theme 承担，本模块保留 Kimi 的对外接口
 * （themePreference / resolvedTheme / setThemePreference）与 meta 主题色切换。
 */
export type ThemePreference = 'system' | 'light' | 'dark'
export type ResolvedTheme = 'light' | 'dark'

const theme = createTheme({
  keys: { theme: 'kimicode.theme', uiStyle: 'kimicode.uistyle' },
  initialStyle: 'miuix',
})

/** 兼容旧接口：主题偏好的三态。 */
const preference = ref<ThemePreference>(
  theme.themeMode.value === 'system' ? 'system' : theme.themeMode.value,
)
const resolved = ref<ResolvedTheme>(theme.currentTheme.value)

/** 界面风格：Miuix（默认）、飞牛原生、默认风格。 */
export const uiStyle = readonly(theme.uiStyle)

function syncMetaTheme(value: ResolvedTheme): void {
  document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]').forEach((meta) => {
    const active = meta.dataset.theme === value
    meta.setAttribute('media', active ? 'all' : 'not all')
    meta.toggleAttribute('data-active', active)
  })
}

function applyTheme(value: ThemePreference): void {
  const current = theme.setThemeMode(value, true)
  preference.value = value
  resolved.value = current
  syncMetaTheme(current)
}

export const themePreference = readonly(preference)
export const resolvedTheme = readonly(resolved)

export function setThemePreference(value: ThemePreference): boolean {
  applyTheme(value)
  try {
    const stored = window.localStorage.getItem('kimicode.theme')
    return value === 'system' ? stored === null : stored === value
  } catch {
    return false
  }
}

/** 切换界面风格并落盘。 */
export function setUiStyle(value: UiStyle): UiStyle {
  return theme.setUiStyle(value, true)
}

export function startTheme(): void {
  // 先按已存偏好写入，避免闪一下默认风格。
  theme.syncDocumentTheme(theme.currentTheme.value, theme.themeMode.value, theme.uiStyle.value)
  syncMetaTheme(theme.currentTheme.value)
  preference.value = theme.themeMode.value === 'system' ? 'system' : theme.themeMode.value
  resolved.value = theme.currentTheme.value
  theme.watchSystemTheme((isDark) => {
    if (theme.themeMode.value === 'system') {
      const current = theme.syncThemeFromSystem(isDark)
      resolved.value = current
      syncMetaTheme(current)
    }
  })
}
