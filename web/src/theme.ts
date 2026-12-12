import { readonly, ref } from 'vue'

export type ThemePreference = 'system' | 'light' | 'dark'
export type ResolvedTheme = 'light' | 'dark'

const STORAGE_KEY = 'kimicode.theme'
const root = document.documentElement
const systemDark = window.matchMedia('(prefers-color-scheme: dark)')
const preference = ref<ThemePreference>(readPreference())
const resolved = ref<ResolvedTheme>('light')

function isPreference(value: string | null): value is ThemePreference {
  return value === 'system' || value === 'light' || value === 'dark'
}

function readPreference(): ThemePreference {
  try {
    const stored = window.localStorage.getItem(STORAGE_KEY)
    if (isPreference(stored)) return stored
    if (stored !== null) window.localStorage.removeItem(STORAGE_KEY)
    return 'system'
  } catch {
    return 'system'
  }
}

function applyTheme(value: ThemePreference): void {
  const theme = value === 'system' ? (systemDark.matches ? 'dark' : 'light') : value
  root.dataset.theme = theme
  resolved.value = theme
  document.querySelectorAll<HTMLMetaElement>('meta[name="theme-color"]').forEach(meta => {
    const metaTheme = meta.dataset.theme
    const active = metaTheme === theme
    meta.setAttribute('media', active ? 'all' : 'not all')
    meta.toggleAttribute('data-active', active)
  })
}

function savePreference(value: ThemePreference): boolean {
  try {
    window.localStorage.setItem(STORAGE_KEY, value)
    return true
  } catch {
    return false
  }
}

export const themePreference = readonly(preference)
export const resolvedTheme = readonly(resolved)

export function setThemePreference(value: ThemePreference): boolean {
  preference.value = value
  const saved = savePreference(value)
  applyTheme(value)
  return saved
}

export function startTheme(): void {
  root.dataset.uiStyle = 'miuix'
  applyTheme(preference.value)
  systemDark.addEventListener('change', () => {
    if (preference.value === 'system') applyTheme('system')
  })
}
