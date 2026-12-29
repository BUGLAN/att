<template>
  <div class="settings-page">
    <!-- 二级导航：放在 fieldset 之外，初始化期间也能切页 / 搜索 -->
    <aside class="settings-nav" aria-label="设置分组">
      <div class="settings-nav__head">
        <h1 class="settings-nav__title">设置</h1>
        <label class="settings-nav__search">
          <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
            <circle cx="11" cy="11" r="7" />
            <path d="M20 20l-3.5-3.5" />
          </svg>
          <input
            v-model="navQuery"
            type="search"
            placeholder="搜索设置项"
            aria-label="搜索设置"
            @keydown.enter.prevent="goFirstMatch"
          >
        </label>
      </div>

      <nav class="settings-nav__groups">
        <div v-for="group in navGroups" :key="group.label" class="settings-nav__group">
          <div class="settings-nav__group-label">{{ group.label }}</div>
          <button
            v-for="item in group.items"
            :key="item.id"
            type="button"
            class="settings-nav__item"
            :aria-current="item.id === activeSection ? 'page' : undefined"
            @click="goSection(item.id)"
          >
            <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
              <path :d="SECTION_ICONS[item.id]" />
            </svg>
            <span>{{ item.label }}</span>
          </button>
        </div>
        <p v-if="!navGroups.length" class="settings-nav__empty">没有匹配「{{ navQuery.trim() }}」的设置项</p>
      </nav>
    </aside>

    <div class="settings-main">
      <header class="settings-main__head">
        <div class="settings-main__crumb">设置 / {{ currentSection.group }}</div>
        <h2 class="settings-main__title">{{ currentSection.label }}</h2>
      </header>

      <!-- 初始化完成前禁用全部表单控件：此阶段 watch(form) 的守卫会丢弃改动，
           用户若在这时勾选开关，改动既不会保存也不会提示（真实踩坑） -->
      <p v-if="!isInitialized" class="settings-pending">正在读取已保存的设置，稍后即可修改…</p>
      <div v-if="settingsLoadError" class="settings-load-error" role="alert">
        <span>读取已保存的设置失败：{{ settingsLoadError }}</span>
        <button class="ui-tbtn" type="button" :disabled="retryingSettingsLoad" @click="retrySettingsLoad">
          {{ retryingSettingsLoad ? '正在重试…' : '重试读取' }}
        </button>
      </div>
      <fieldset class="settings-fieldset" :disabled="!isInitialized">
        <component :is="SECTION_COMPONENTS[activeSection]" :key="activeSection" />
      </fieldset>
    </div>
  </div>
</template>

<script setup>
import { computed, onMounted, onUnmounted, provide, ref, watch } from 'vue'
import { useAppStore } from '@/stores/app'
import { useSettingsStore } from '@/stores/settings'
import { useSettings, usePresets } from '@/composables/useSettings'
import { resolveDefaultPresetId, resolveRewritePresetId, suggestNewName } from './presetLogic.mjs'
import { useElectron } from '@/composables/useElectron'
import {
  TRANSIENT_CREDENTIAL_FIELDS,
  buildSettingsPayload as buildSettingsPayloadFromForm,
  hasPendingSettingsEdits,
  normalizeSettingsForm,
  serializeSavedSettingsPayload,
  serverOwnedPatch,
  submittedCredentialClearPatch
} from './settingsFormSync.mjs'
import { createLatestSaveQueue } from './settingsSaveQueue.mjs'
import { isWetypeProvider, needsCredentialCheck, requiresCredential } from './onlineEngineStatus.mjs'
import { supportsStreaming } from './asrEngineStatus.mjs'
import { useAsrCredentialCheck } from '@/composables/useAsrCredentialCheck'
import {
  captureHotkey,
  clearHotkey as clearHotkeyPatch,
  HOTKEY_CAPTURE_ATTR,
  hotkeyCaptureFieldOf,
  hotkeyCaptureKeyAction,
  isHotkeyEnabled,
  resetHotkey as resetHotkeyPatch
} from './settingsHotkeys.mjs'
import { SETTINGS_CTX } from './settingsContext.js'
import { DEFAULT_SECTION_ID, buildNavGroups, findSection, resolveSectionId } from './settingsNav.mjs'
import SettingsRecordingPage from './pages/SettingsRecordingPage.vue'
import SettingsHotkeyPage from './pages/SettingsHotkeyPage.vue'
import SettingsClipboardPage from './pages/SettingsClipboardPage.vue'
import SettingsOutputPage from './pages/SettingsOutputPage.vue'
import SettingsAsrPage from './pages/SettingsAsrPage.vue'
import SettingsLlmPage from './pages/SettingsLlmPage.vue'
import SettingsPresetsPage from './pages/SettingsPresetsPage.vue'
import SettingsAssistantPage from './pages/SettingsAssistantPage.vue'
import SettingsTranslatePage from './pages/SettingsTranslatePage.vue'
import SettingsStartupWindowPage from './pages/SettingsStartupWindowPage.vue'
import SettingsPermissionsPage from './pages/SettingsPermissionsPage.vue'
import SettingsDiagnosticsPage from './pages/SettingsDiagnosticsPage.vue'
import SettingsAboutPage from './pages/SettingsAboutPage.vue'

const SECTION_COMPONENTS = {
  recording: SettingsRecordingPage,
  hotkey: SettingsHotkeyPage,
  clipboard: SettingsClipboardPage,
  output: SettingsOutputPage,
  asr: SettingsAsrPage,
  llm: SettingsLlmPage,
  presets: SettingsPresetsPage,
  assistant: SettingsAssistantPage,
  translate: SettingsTranslatePage,
  'startup-window': SettingsStartupWindowPage,
  permissions: SettingsPermissionsPage,
  diagnostics: SettingsDiagnosticsPage,
  about: SettingsAboutPage
}

const SECTION_ICONS = {
  recording: 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zM5 11a7 7 0 0 0 14 0M12 18v3',
  hotkey: 'M3 7h18v10H3zM7 11h.01M11 11h.01M15 11h.01M8 14h8',
  clipboard: 'M9 3h6v4H9zM7 5H5v16h14V5h-2M9 12h6M9 16h4',
  output: 'M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8zM19 17l.8 2.2L22 20l-2.2.8L19 23l-.8-2.2L16 20l2.2-.8z',
  asr: 'M3 12h2M7 8v8M11 5v14M15 9v6M19 7v10',
  llm: 'M7 7h10v10H7zM10 3v4M14 3v4M10 17v4M14 17v4M3 10h4M3 14h4M17 10h4M17 14h4',
  presets: 'M4 6h16M4 12h10M4 18h7',
  assistant: 'M4 4h16v13H10l-5 4v-4H4zM8 9h8M8 13h5',
  translate: 'M4 6h9M8.5 4v2M11 6c-.8 3.6-3.2 6.4-6.5 8M6.5 9.5c1 1.9 2.8 3.5 5 4.5M12.5 20l4-9.5 4 9.5M14 16.8h5',
  'startup-window': 'M5 5h14v10H5zM8 19h8M12 15v4M8 9h8M12 7v4',
  permissions: 'M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z',
  diagnostics: 'M3 12h4l3-7 4 14 3-7h4',
  about: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 11v6M12 7.5h.01'
}

// 上次停留的分页：仅作本机便利，读写失败（隐私模式 / 存储被禁）时回落默认页
const SECTION_STORAGE_KEY = 'att.settings.section'

function readStoredSection() {
  try {
    return window.localStorage.getItem(SECTION_STORAGE_KEY) || ''
  } catch {
    return ''
  }
}

function writeStoredSection(id) {
  try {
    window.localStorage.setItem(SECTION_STORAGE_KEY, id)
  } catch {
    // 忽略：不影响切页本身
  }
}

const appStore = useAppStore()
const settingsStore = useSettingsStore()
const { settings } = useSettings()
const credential = useAsrCredentialCheck()
const { presets, defaultPresetId, loadPresets } = usePresets()
const { syncDesktopSettings, syncInputSettings, platform, isDesktop, listAudioDevices, setHotkeyCapture } = useElectron()

const form = ref({})
const audioInputDevices = ref([])
// 正在录入哪个快捷键：HOTKEY_TARGETS 里的字段名（含 voice_rewrite_hotkey）或 null
const captureTarget = ref(null)
const hotkeySkills = ref([])
let pendingModifiers = null
watch(() => Boolean(captureTarget.value), (active) => {
  void setHotkeyCapture(active).catch(() => {
    hotkeyError.value = '无法切换全局快捷键录入状态'
  })
})
const isCapturingHotkey = computed(() => captureTarget.value === 'hotkey')
const isCapturingToggleHotkey = computed(() => captureTarget.value === 'record_toggle_hotkey')
const isCapturingPanelHotkey = computed(() => captureTarget.value === 'clipboard_panel_hotkey')
const isCapturingRewriteHotkey = computed(() => captureTarget.value === 'rewrite_hotkey')
const isCapturingShowMainWindowHotkey = computed(() => captureTarget.value === 'show_main_window_hotkey')
const isCapturingVoiceRewriteHotkey = computed(() => captureTarget.value === 'voice_rewrite_hotkey')
const isCapturingCyclePresetHotkey = computed(() => captureTarget.value === 'cycle_preset_hotkey')
const isCapturingTranslateHotkey = computed(() => captureTarget.value === 'translate_hotkey')
const hotkeyError = ref('')

const selectedPresetId = ref('')
const isInitialized = ref(false)
const settingsLoadError = ref('')
const retryingSettingsLoad = ref(false)
const syncDepth = ref(0)
const isSavingSettings = ref(false)
const isSavingPreset = ref(false)
const lastSavedSettingsSnapshot = ref('')
const lastSavedPresetId = ref('')

// 全部预设：内置（只读）在前，自定义在后；下拉框与预设页都用它
const allPresets = computed(() => presets.value)
const isSyncing = computed(() => syncDepth.value > 0)
const streamingRuntimeAvailable = computed(() => (
  settingsStore.runtimeStatus.streaming_available === true &&
  supportsStreaming(
    settingsStore.settings.asr_provider,
    platform,
    settingsStore.runtimeStatus.wetype_engine?.platform_supported === true
  )
))
// 流式录音的运行时提示：可用时不打扰，不可用时只说原因。
// 后端还没切到流式（保存防抖中）时不下结论，免得选中流式的瞬间闪一下误报
const streamingRuntimeSummary = computed(() => {
  const runtime = settingsStore.runtimeStatus
  if (streamingRuntimeAvailable.value || runtime.recording_mode !== 'streaming') {
    return ''
  }
  return runtime.streaming_error || '流式录音暂不可用，请改用单段或多段。'
})
const activeSection = ref(resolveSectionId(appStore.settingsSection || readStoredSection() || DEFAULT_SECTION_ID))
const currentSection = computed(() => findSection(activeSection.value))
const navQuery = ref('')
const navGroups = computed(() => buildNavGroups(navQuery.value))

function syncFormFromSettings() {
  runSyncUpdate(() => {
    normalizeSettings(settings.value)
    selectedPresetId.value = resolveSelectedPresetId()
    lastSavedSettingsSnapshot.value = serializeSettingsPayload(buildSettingsPayload())
    lastSavedPresetId.value = selectedPresetId.value
  })
}

async function retrySettingsLoad() {
  retryingSettingsLoad.value = true
  try {
    await settingsStore.loadSettings()
    settingsLoadError.value = ''
    syncFormFromSettings()
    appStore.showToast('已重新读取设置', { tone: 'success' })
  } catch (error) {
    settingsLoadError.value = String(error?.message || error)
    appStore.showToast('读取设置仍然失败', { tone: 'error' })
  } finally {
    retryingSettingsLoad.value = false
  }
}

function goSection(id) {
  const next = resolveSectionId(id)
  if (next !== activeSection.value) {
    // 离开快捷键页时结束录入，否则下一次按键会被悄悄录成快捷键
    stopHotkeyCapture()
    activeSection.value = next
  }
  writeStoredSection(next)
}

function goFirstMatch() {
  const first = navGroups.value[0]?.items[0]
  if (first) {
    goSection(first.id)
  }
}

// 两种录音方式的快捷键可以为空（开关为否）：空时输入框显示占位文案
const hotkeyDisplay = computed(() => {
  return isHotkeyEnabled(form.value, 'hotkey') ? form.value.hotkey?.display || '' : ''
})
const toggleHotkeyDisplay = computed(() => {
  return isHotkeyEnabled(form.value, 'record_toggle_hotkey') ? form.value.record_toggle_hotkey?.display || '' : ''
})
const showMainWindowHotkeyDisplay = computed(() => {
  return isHotkeyEnabled(form.value, 'show_main_window_hotkey') ? form.value.show_main_window_hotkey?.display || '' : ''
})
const panelHotkeyDisplay = computed(() => {
  return form.value.clipboard_panel_hotkey?.display || '点击录入快捷键'
})
const rewriteHotkeyDisplay = computed(() => {
  return form.value.rewrite_hotkey?.display || '点击录入快捷键'
})
const translateHotkeyDisplay = computed(() => {
  return form.value.translate_hotkey?.display || '点击录入快捷键'
})
const voiceRewriteHotkeyDisplay = computed(() => {
  return isHotkeyEnabled(form.value, 'voice_rewrite_hotkey')
    ? form.value.voice_rewrite_hotkey?.display || ''
    : ''
})
const cyclePresetHotkeyDisplay = computed(() => {
  return isHotkeyEnabled(form.value, 'cycle_preset_hotkey')
    ? form.value.cycle_preset_hotkey?.display || ''
    : ''
})

function getDefaultHotkey() {
  if (platform === 'darwin') {
    return {
      modifiers: ['cmd', 'shift'],
      key: 'r',
      display: '⌘⇧R'
    }
  }

  if (platform === 'win32') {
    return {
      modifiers: ['win', 'alt'],
      key: null,
      display: 'Win+Alt'
    }
  }

  return {
    modifiers: ['ctrl', 'shift'],
    key: 'r',
    display: 'Ctrl+Shift+R'
  }
}

// 剪贴板悬浮框默认 ⌃⌥V / Ctrl+Alt+V（与 Rust 侧 HotkeyBinding::default_for 一致）
function getDefaultPanelHotkey() {
  return normalizeHotkeyConfig({ modifiers: ['ctrl', 'alt'], key: 'v' })
}

// 优化选中文本默认 ⌥A / Alt+A（与 Rust 侧 HotkeyBinding::default_for 一致）
function getDefaultRewriteHotkey() {
  return normalizeHotkeyConfig({ modifiers: ['alt'], key: 'a' })
}

// 翻译选中文本默认 ⌥T / Alt+T（与 Rust 侧 HotkeyBinding::default_for 一致）
function getDefaultTranslateHotkey() {
  return normalizeHotkeyConfig({ modifiers: ['alt'], key: 't' })
}

function getDefaultHotkeyFor(field) {
  if (field === 'clipboard_panel_hotkey') return getDefaultPanelHotkey()
  if (field === 'rewrite_hotkey') return getDefaultRewriteHotkey()
  if (field === 'translate_hotkey') return getDefaultTranslateHotkey()
  // 按住录音、点按录音的默认组合相同（点按录音默认为空，同键时只能启用一种）
  return getDefaultHotkey()
}

function buildHotkeyDisplay(modifiers, key) {
  const map = {
    alt: platform === 'darwin' ? '⌥' : 'Alt',
    ctrl: platform === 'darwin' ? '⌃' : 'Ctrl',
    cmd: platform === 'darwin' ? '⌘' : 'Cmd',
    shift: platform === 'darwin' ? '⇧' : 'Shift',
    win: 'Win'
  }

  const modifierText = sortHotkeyModifiers(modifiers).map((modifier) => map[modifier] || modifier)
  return [...modifierText, key ? String(key).toUpperCase() : null].filter(Boolean).join(platform === 'darwin' ? '' : '+')
}

function sortHotkeyModifiers(modifiers = []) {
  const priority = {
    cmd: 0,
    win: 0,
    ctrl: 1,
    alt: 2,
    shift: 3
  }

  return [...modifiers].sort((left, right) => {
    const leftPriority = priority[left] ?? Number.MAX_SAFE_INTEGER
    const rightPriority = priority[right] ?? Number.MAX_SAFE_INTEGER
    if (leftPriority !== rightPriority) {
      return leftPriority - rightPriority
    }
    return left.localeCompare(right)
  })
}

function normalizeHotkeyConfig(hotkey, fallback = getDefaultHotkey()) {
  if (!Array.isArray(hotkey?.modifiers) || hotkey.modifiers.length === 0) {
    return fallback
  }

  const modifiers = sortHotkeyModifiers(
    hotkey.modifiers
      .map((modifier) => String(modifier || '').toLowerCase())
      .filter((modifier, index, array) => modifier && array.indexOf(modifier) === index)
  )
  const key = typeof hotkey?.key === 'string' && hotkey.key.length === 1
    ? hotkey.key.toLowerCase()
    : null

  if (!key && modifiers.length < 2) {
    return fallback
  }

  return {
    modifiers,
    key,
    display: buildHotkeyDisplay(modifiers, key)
  }
}

/** 快捷键按字段归一：剪贴板悬浮框、优化选中文本有各自的默认键；语音改写、切换预设默认没有组合键 */
function normalizeHotkeyField(field, hotkey) {
  if (field === 'clipboard_panel_hotkey') return normalizeHotkeyConfig(hotkey, getDefaultPanelHotkey())
  if (field === 'rewrite_hotkey') return normalizeHotkeyConfig(hotkey, getDefaultRewriteHotkey())
  if (field === 'translate_hotkey') return normalizeHotkeyConfig(hotkey, getDefaultTranslateHotkey())
  if (['voice_rewrite_hotkey', 'cycle_preset_hotkey', 'assistant_open_hotkey', 'assistant_voice_hotkey'].includes(field)) {
    return normalizeHotkeyConfig(hotkey, null)
  }
  return normalizeHotkeyConfig(hotkey)
}

function normalizeSettings(value = {}) {
  form.value = normalizeSettingsForm(value, { previous: form.value, normalizeHotkey: normalizeHotkeyField })
}

// 数字框被清空时回落到上次保存的值（服务端设置），见 NUMERIC_SETTINGS_DEFAULTS
function buildSettingsPayload() {
  return buildSettingsPayloadFromForm(form.value, { saved: settings.value, normalizeHotkey: normalizeHotkeyField })
}

function serializeSettingsPayload(payload) {
  return JSON.stringify(payload)
}

// 默认预设已不存在（被删 / 文件改名）时回退「通用优化」，再否则第一个
function resolveSelectedPresetId() {
  return resolveDefaultPresetId(defaultPresetId.value, allPresets.value)
}

function runSyncUpdate(callback) {
  syncDepth.value += 1

  try {
    callback()
  } finally {
    Promise.resolve().then(() => {
      syncDepth.value = Math.max(0, syncDepth.value - 1)
    })
  }
}

async function loadAudioInputDevices() {
  // Tauri 模式下不触碰 getUserMedia：页面是 v-show 常驻挂载，挂载即请求麦克风
  // 会触发系统权限弹窗。采集在 Rust 侧（cpal），设备按名称选择，枚举也走 Rust 命令。
  if (isDesktop) {
    try {
      const names = await listAudioDevices()
      audioInputDevices.value = (names || []).map((name) => ({ deviceId: name, label: name }))
    } catch (error) {
      console.error('Failed to list audio input devices:', error)
      audioInputDevices.value = []
    }
    return
  }

  try {
    await navigator.mediaDevices.getUserMedia({ audio: true })
    const devices = await navigator.mediaDevices.enumerateDevices()
    audioInputDevices.value = devices.filter((device) => device.kind === 'audioinput')
  } catch (error) {
    console.error('Failed to enumerate audio input devices:', error)
  }
}

// 打开预设弹窗：传入 preset 时打开该预设，否则打开当前默认预设。
// 内置预设只读 → 查看；自定义预设 → 直接编辑
function openPresetModal(preset) {
  const target = (preset?.id ? preset : null) ||
    allPresets.value.find((item) => item.id === selectedPresetId.value) ||
    allPresets.value[0] ||
    null

  if (!target) {
    return
  }

  settingsStore.presetEditor = {
    mode: target.is_builtin === false ? 'edit' : 'view',
    preset: target,
    name: target.name,
    prompt_template: target.prompt_template || ''
  }
  appStore.openModal('presetEdit')
}

// 新增空白自定义预设
function openPresetCreator() {
  settingsStore.presetEditor = {
    mode: 'create',
    preset: null,
    name: suggestNewName(allPresets.value),
    prompt_template: ''
  }
  appStore.openModal('presetEdit')
}

// 删除自定义预设：后端负责把正被选用处回退（默认 → 通用优化，优化选中文本 → 跟随默认），
// store 随后重拉设置与列表，这里的 watch 会把表单同步到回退后的值
async function deletePreset(preset) {
  try {
    await settingsStore.deletePreset(preset.id)
    appStore.showToast(`已删除预设「${preset.name}」`, { tone: 'success' })
  } catch (error) {
    appStore.showToast(String(error?.message || error), { tone: 'error' })
    throw error
  }
}

function startHotkeyCapture(target = 'hotkey') {
  hotkeyError.value = ''
  // 录入只在焦点留在这个录入框时生效（见 hotkeyCaptureKeyAction）：个别 WebView 点只读输入框不给焦点，这里补一下。
  // 先聚焦再进入录入：聚焦会让别的录入框失焦，它的 blur 会把录入状态清掉
  const input = document.querySelector(`[${HOTKEY_CAPTURE_ATTR}="${CSS.escape(target)}"]`)
  if (input && document.activeElement !== input) {
    input.focus()
  }
  pendingModifiers = null
  captureTarget.value = target
}

function stopHotkeyCapture() {
  pendingModifiers = null
  captureTarget.value = null
}

function applyHotkeyCapture(target, next) {
  // 两个全局快捷键撞键时只会触发其中一个（后端同样会拒绝保存）；可清空的快捷键录入即启用
  const result = captureHotkey(form.value, target, next, hotkeySkills.value)
  if (result.error) {
    hotkeyError.value = result.error
    appStore.showToast(result.error, { tone: 'error' })
    return
  }
  hotkeyError.value = ''
  Object.assign(form.value, result.patch)
}

function resetHotkey(target = 'hotkey') {
  stopHotkeyCapture()
  const result = resetHotkeyPatch(form.value, target, getDefaultHotkeyFor(target))
  if (result.error) {
    hotkeyError.value = result.error
    return
  }
  hotkeyError.value = ''
  Object.assign(form.value, result.patch)
}

/** 清空可清空的快捷键（按住 / 点按录音、语音改写）：只关开关，组合保留 */
function clearHotkey(target) {
  stopHotkeyCapture()
  const patch = clearHotkeyPatch(target, form.value)
  if (patch) {
    hotkeyError.value = ''
    Object.assign(form.value, patch)
  }
}

/** KeyA–KeyZ / Digit0–9 → 'a'–'z' / '0'–'9'；修饰键与其他键返回 null（旧版只支持字母数字主键） */
function hotkeyKeyFromCode(code) {
  const match = /^(?:Key([A-Z])|Digit([0-9]))$/.exec(String(code || ''))
  return match ? (match[1] || match[2]).toLowerCase() : null
}

function handleHotkeyKeydown(event) {
  const target = captureTarget.value
  const action = hotkeyCaptureKeyAction({
    target,
    focusedField: hotkeyCaptureFieldOf(document.activeElement),
    key: event.key
  })
  if (action === 'ignore') {
    return
  }
  if (action === 'release') {
    // 焦点已经不在录入框（切了页面、点了别的输入框）：退出录入，这次按键照常交给页面
    stopHotkeyCapture()
    return
  }

  event.preventDefault()
  event.stopPropagation()

  if (action === 'cancel') {
    stopHotkeyCapture()
    return
  }

  const modifiers = []
  if (event.altKey) modifiers.push('alt')
  if (event.ctrlKey) modifiers.push('ctrl')
  if (event.metaKey) modifiers.push(platform === 'darwin' ? 'cmd' : 'win')
  if (event.shiftKey) modifiers.push('shift')

  // 主键按物理键位取（event.code）：Mac 上 ⌥V 的 event.key 是「√」、⇧1 是「!」，
  // 按字符录会存成后端不认的组合，被悄悄回落成默认快捷键
  const key = hotkeyKeyFromCode(event.code)

  if (event.repeat) return
  if (['Alt', 'Control', 'Meta', 'Shift'].includes(event.key)) {
    // 等松开时再确认纯修饰键，给 Ctrl+Shift+字母之类的组合留出主键。
    pendingModifiers = modifiers.length >= 2 ? modifiers : null
    return
  }
  pendingModifiers = null
  if (!key || !modifiers.length) {
    hotkeyError.value = '请使用修饰键加字母或数字，或同时按下至少两个修饰键'
    return
  }
  applyHotkeyCapture(target, normalizeHotkeyConfig({ modifiers, key }))
  stopHotkeyCapture()
}

function handleHotkeyKeyup(event) {
  if (!captureTarget.value || !pendingModifiers || !['Alt', 'Control', 'Meta', 'Shift'].includes(event.key)) return
  if (hotkeyCaptureFieldOf(document.activeElement) === captureTarget.value) {
    event.preventDefault()
    event.stopPropagation()
    applyHotkeyCapture(captureTarget.value, normalizeHotkeyConfig({ modifiers: pendingModifiers }))
  }
  stopHotkeyCapture()
}

async function handleSave() {
  if (!isInitialized.value || isSyncing.value) {
    return
  }

  const payload = buildSettingsPayload()
  const snapshot = serializeSettingsPayload(payload)

  if (snapshot === lastSavedSettingsSnapshot.value) {
    return
  }

  isSavingSettings.value = true
  // 本次提交时表单里的凭据草稿：保存期间用户若输入了新 Token / 重新勾了清除，
  // 只能清掉仍等于提交值的字段，不能把新值一并清空
  const submittedCredentials = Object.fromEntries(
    TRANSIENT_CREDENTIAL_FIELDS.map((field) => [field, form.value[field]])
  )
  // 保存前的服务端设置：用来判断这次是否换了在线引擎的凭据（换了就重新验证）
  const previous = { ...settings.value }

  try {
    await settingsStore.saveSettings(payload)

    // 提交后清掉本次已提交的凭据草稿；快照按「本次实际提交的载荷」建立，
    // 不能按当前表单重算——保存期间的新改动属于下一笔待保存内容。
    Object.assign(form.value, submittedCredentialClearPatch(form.value, submittedCredentials))
    Object.assign(form.value, serverOwnedPatch(settings.value))
    lastSavedSettingsSnapshot.value = serializeSavedSettingsPayload(payload)

    // 填了新 Token、改了 Resource ID / 接入点或换了在线引擎：后台做一次真实验证，不阻塞保存
    if (
      needsCredentialCheck(payload, previous) &&
      (isWetypeProvider(payload.asr_provider) || serverOwnedPatch(settings.value)[`${payload.asr_provider}_api_key_set`])
    ) {
      credential.verify(payload.asr_provider)
    }

    const inputSyncResult = await syncInputSettings({
      hotkey: payload.hotkey
    })
    if (inputSyncResult?.success === false) {
      throw new Error(inputSyncResult.error || '桌面输入同步失败')
    }

    await syncDesktopSettings({
      pause_audio_on_recording: payload.pause_audio_on_recording
    })
  } finally {
    isSavingSettings.value = false
  }
}

async function handleDefaultPresetSave() {
  if (!isInitialized.value || isSyncing.value) {
    return
  }

  const presetIds = new Set(allPresets.value.map((preset) => preset.id))
  if (!selectedPresetId.value || !presetIds.has(selectedPresetId.value)) {
    return
  }

  if (selectedPresetId.value === lastSavedPresetId.value) {
    return
  }

  isSavingPreset.value = true

  try {
    await settingsStore.setDefaultPreset(selectedPresetId.value)
    lastSavedPresetId.value = selectedPresetId.value
  } finally {
    isSavingPreset.value = false
  }
}

function debounce(fn, delay) {
  let timer = null
  return function(...args) {
    if (timer) clearTimeout(timer)
    timer = setTimeout(() => fn.apply(this, args), delay)
  }
}

function showSaveError(prefix, error) {
  const detail = error?.message || String(error || '')
  appStore.showToast(detail ? `${prefix}：${detail}` : prefix, { tone: 'error' })
}

const settingsSaveQueue = createLatestSaveQueue(handleSave, {
  onError: (error) => {
    console.error('[Settings] 自动保存失败:', error)
    showSaveError('保存设置失败', error)
  }
})
const presetSaveQueue = createLatestSaveQueue(handleDefaultPresetSave, {
  onError: (error) => {
    console.error('[Settings] 默认预设保存失败:', error)
    showSaveError('设置默认预设失败', error)
  }
})

const debouncedSaveSettings = debounce(() => settingsSaveQueue.request(), 500)
const debouncedSavePreset = debounce(() => presetSaveQueue.request(), 500)

watch(settings, (value) => {
  runSyncUpdate(() => {
    // 用户有未提交的改动时不要用服务端值重建表单：
    // 否则刚改的项会被静默回滚，待保存内容也会被判成「无变化」而丢掉（真实踩坑）
    if (hasPendingSettingsEdits({
      initialized: isInitialized.value,
      draftSnapshot: serializeSettingsPayload(buildSettingsPayload()),
      savedSnapshot: lastSavedSettingsSnapshot.value
    })) {
      // 不重建表单，但「密钥是否已保存」只由服务端维护，必须照常跟随（见 serverOwnedPatch）
      Object.assign(form.value, serverOwnedPatch(value))
      return
    }

    normalizeSettings(value)
    lastSavedSettingsSnapshot.value = serializeSettingsPayload(buildSettingsPayload())
  })
}, { immediate: true, deep: true })

watch([defaultPresetId, allPresets], () => {
  runSyncUpdate(() => {
    selectedPresetId.value = resolveSelectedPresetId()
    lastSavedPresetId.value = selectedPresetId.value
  })
}, { immediate: true, deep: true })

// 「优化选中文本」选的预设被删掉（或别处改了文件）时回退「跟随默认」，避免下拉框空白、把失效 id 写回去。
// 列表为空（还没加载 / 加载失败）时不动，防止误清
watch(allPresets, (list) => {
  if (!isInitialized.value || !list.length || !form.value.rewrite_preset_id) {
    return
  }
  const resolved = resolveRewritePresetId(form.value.rewrite_preset_id, list)
  if (resolved !== form.value.rewrite_preset_id) {
    form.value.rewrite_preset_id = resolved
  }
})

watch(form, () => {
  if (!isInitialized.value || isSyncing.value) {
    return
  }
  debouncedSaveSettings()
}, { deep: true })

watch(selectedPresetId, () => {
  if (!isInitialized.value || isSyncing.value) {
    return
  }
  debouncedSavePreset()
})

// 外部跳转（转文字页「去设置」、托盘等）：切到指定分页后清空，下次同一目标仍能触发
watch(() => appStore.settingsSection, (section) => {
  if (!section) {
    return
  }
  goSection(section)
  appStore.settingsSection = ''
}, { immediate: true })

provide(SETTINGS_CTX, {
  form,
  audioInputDevices,
  streamingRuntimeSummary,
  allPresets,
  selectedPresetId,
  openPresetModal,
  openPresetCreator,
  deletePreset,
  hotkeyDisplay,
  isCapturingHotkey,
  toggleHotkeyDisplay,
  isCapturingToggleHotkey,
  showMainWindowHotkeyDisplay,
  isCapturingShowMainWindowHotkey,
  panelHotkeyDisplay,
  isCapturingPanelHotkey,
  rewriteHotkeyDisplay,
  isCapturingRewriteHotkey,
  voiceRewriteHotkeyDisplay,
  isCapturingVoiceRewriteHotkey,
  cyclePresetHotkeyDisplay,
  isCapturingCyclePresetHotkey,
  translateHotkeyDisplay,
  isCapturingTranslateHotkey,
  hotkeyError,
  captureTarget,
  hotkeySkills,
  startHotkeyCapture,
  stopHotkeyCapture,
  resetHotkey,
  clearHotkey,
  goSection
})

onMounted(async () => {
  // 用 allSettled：任意一项初始化失败（健康探测超时、provider 列表异常等）都不能
  // 让下面的 isInitialized 停在 false —— 那会让此后所有设置保存被守卫静默跳过
  const initResults = await Promise.allSettled([
    settingsStore.loadSettings(),
    settingsStore.loadRuntimeStatus(),
    loadPresets(),
    loadAudioInputDevices()
  ])

  initResults
    .filter((result) => result.status === 'rejected')
    .forEach((result, index) => {
      console.warn('[Settings] 初始化子步骤失败：', index, result.reason)
    })

  if (initResults[0].status === 'rejected') {
    settingsLoadError.value = String(initResults[0].reason?.message || initResults[0].reason)
  }

  syncFormFromSettings()

  isInitialized.value = true
  window.addEventListener('keydown', handleHotkeyKeydown, true)
  window.addEventListener('keyup', handleHotkeyKeyup, true)
  window.addEventListener('blur', stopHotkeyCapture)

  // 启动时验证一次当前在线引擎的凭据（豆包只握手不推音频），首页的「已就绪」才可信
  const provider = settings.value.asr_provider
  if (
    (isWetypeProvider(provider) && platform === 'win32') ||
    (requiresCredential(provider) && serverOwnedPatch(settings.value)[`${provider}_api_key_set`])
  ) {
    credential.verify(provider)
  }
})

onUnmounted(() => {
  settingsSaveQueue.dispose()
  presetSaveQueue.dispose()
  window.removeEventListener('keydown', handleHotkeyKeydown, true)
  window.removeEventListener('keyup', handleHotkeyKeyup, true)
  window.removeEventListener('blur', stopHotkeyCapture)
  if (captureTarget.value) void setHotkeyCapture(false)
})
</script>

<style scoped>
/* 两栏：左侧二级导航随外层 .page-view 滚动时吸顶，右侧为当前分页。
   内容列最宽 760px（再宽说明文字行太长），两栏整体在页面容器里水平居中，
   宽窗口下不再贴左、右侧留出一块空白 */
.settings-page {
  display: grid;
  grid-template-columns: 216px minmax(0, 760px);
  justify-content: center;
  gap: var(--s-6);
  align-items: start;
}

.settings-nav {
  position: sticky;
  top: 0;
  display: flex;
  flex-direction: column;
  max-height: calc(100vh - var(--titlebar-height) - 2 * var(--space-xl));
  background: var(--bg-surface);
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  box-shadow: var(--edge-hi);
  overflow: hidden;
}

.settings-nav__head {
  padding: var(--s-4) var(--s-3) var(--s-3);
}

.settings-nav__title {
  margin: 0 0 var(--s-3);
  padding: 0 var(--s-1);
  font-size: var(--fs-lg);
  font-weight: 600;
  color: var(--text-1);
}

.settings-nav__search {
  display: flex;
  align-items: center;
  gap: var(--s-2);
  height: 34px;
  padding: 0 var(--s-2);
  border-radius: var(--r-sm);
  background: var(--bg-raise);
  border: 1px solid var(--line-strong);
  color: var(--text-3);
  transition: border-color var(--t-fast) var(--ease);
}

.settings-nav__search:focus-within {
  border-color: var(--accent-line-strong);
}

.settings-nav__search svg {
  flex: none;
  width: 14px;
  height: 14px;
  stroke: currentColor;
  stroke-width: 2;
  stroke-linecap: round;
}

.settings-nav__search input {
  flex: 1;
  min-width: 0;
  border: none;
  outline: none;
  background: transparent;
  color: var(--text-1);
  font: inherit;
  font-size: var(--fs-sm);
}

.settings-nav__groups {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: var(--s-3);
  padding: var(--s-1) var(--s-2) var(--s-4);
}

.settings-nav__group {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.settings-nav__group-label {
  padding: 0 var(--s-2) 6px;
  font-size: 11px;
  font-weight: 600;
  letter-spacing: 0.08em;
  color: var(--text-3);
}

.settings-nav__item {
  display: flex;
  align-items: center;
  gap: 10px;
  width: 100%;
  height: 36px;
  padding: 0 var(--s-2);
  border: none;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--text-2);
  font-size: var(--fs-sm);
  text-align: left;
  cursor: pointer;
  transition: background-color var(--t-fast) var(--ease), color var(--t-fast) var(--ease);
}

.settings-nav__item span {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

.settings-nav__item svg {
  flex: none;
  width: 16px;
  height: 16px;
  stroke: currentColor;
  stroke-width: 1.8;
  stroke-linecap: round;
  stroke-linejoin: round;
}

.settings-nav__item:hover {
  background: var(--bg-raise);
  color: var(--text-1);
}

.settings-nav__item:focus-visible {
  outline: none;
  box-shadow: var(--focus-ring);
}

.settings-nav__item[aria-current='page'] {
  background: var(--accent-dim);
  color: var(--accent-hi);
}

.settings-nav__empty {
  padding: var(--s-2);
  font-size: var(--fs-cap);
  color: var(--text-3);
  line-height: 1.6;
}

.settings-main {
  container: settings-main / inline-size;
  display: flex;
  flex-direction: column;
  gap: var(--s-4);
  min-width: 0;
}

/* 内容列过窄（800px 窗口 + 展开的主侧栏只剩约 340px）时，
   「说明 | 320px 控件」两列会把说明挤成一字一行：改为上下排，开关仍留在右侧 */
@container settings-main (max-width: 520px) {
  .settings-main :deep(.setting-item) {
    grid-template-columns: minmax(0, 1fr);
    gap: var(--s-2);
  }

  .settings-main :deep(.setting-item:has(> .toggle-switch)) {
    grid-template-columns: minmax(0, 1fr) auto;
    gap: var(--s-3);
  }
}

.settings-main__head {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: var(--s-1);
}

.settings-main__crumb {
  font-size: var(--fs-cap);
  color: var(--text-3);
}

.settings-main__title {
  margin: 0;
  font-size: var(--fs-xl);
  font-weight: 600;
  color: var(--text-1);
}

/* 外壳里的待加载提示不再挂在卡片顶部，改成独立提示条 */
.settings-pending {
  border: 1px solid var(--line);
  border-radius: var(--r-md);
}

.settings-load-error {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--s-3);
  padding: var(--s-3) var(--s-4);
  border: 1px solid color-mix(in srgb, var(--err) 35%, var(--line));
  border-radius: var(--r-md);
  color: var(--err);
}

/* 最小窗口（800px）下侧栏仍在：导航收窄，内容区留足宽度 */
@media (max-width: 1100px) {
  .settings-page {
    grid-template-columns: 164px minmax(0, 760px);
    gap: var(--s-4);
  }

  .settings-nav__head {
    padding: var(--s-3) var(--s-2) var(--s-2);
  }

  .settings-nav__groups {
    padding-inline: var(--s-1);
  }
}
</style>
