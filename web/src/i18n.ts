import { createI18n } from 'fnos-console-ui/i18n'
import { zhCN } from './locales/zh-CN'
import { en } from './locales/en'

/**
 * 管理页多语言。
 *
 * 词典由本项目维护，语言检测、存储、插值与回退规则由 fnos-console-ui/i18n 承担。
 * 存储键沿用本项目命名空间，不与其他应用共用。
 */
export const i18n = createI18n({
  storageKey: 'kimicode.locale',
  dictionaries: { 'zh-CN': zhCN, en },
})

export type MessageKey = keyof typeof zhCN

export const {
  localeMode,
  currentLocale,
  setLocaleMode,
  toggleLocale,
  syncLocaleFromStorage,
  syncLocaleFromSystem,
  syncDocumentLocale,
} = i18n

/** 翻译当前语言。键不存在时回退到中文，完全不存在时返回键本身。 */
export function t(key: MessageKey, params?: Record<string, string | number>): string {
  return i18n.t(key, params)
}

export type { Locale } from 'fnos-console-ui/i18n'
