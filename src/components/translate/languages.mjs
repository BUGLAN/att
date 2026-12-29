// 划词翻译的语言与模式（设置页与悬浮窗共用；语种码与 Rust 侧 att_core::translate::LANGUAGES 一致）。

export const LANGUAGES = Object.freeze([
  { code: 'zh-CN', label: '简体中文' },
  { code: 'zh-TW', label: '繁体中文' },
  { code: 'en', label: '英语' },
  { code: 'ja', label: '日语' },
  { code: 'ko', label: '韩语' },
  { code: 'fr', label: '法语' },
  { code: 'de', label: '德语' },
  { code: 'es', label: '西班牙语' },
  { code: 'ru', label: '俄语' }
])

export const AUTO_SOURCE = Object.freeze({ code: 'auto', label: '自动检测' })

export const MODES = Object.freeze([
  { value: 'quick', label: '快速翻译', short: '快速' },
  { value: 'learn', label: '学习解读', short: '解读' }
])

export function languageLabel(code) {
  if (code === AUTO_SOURCE.code) return AUTO_SOURCE.label
  return LANGUAGES.find((language) => language.code === code)?.label || code || ''
}
