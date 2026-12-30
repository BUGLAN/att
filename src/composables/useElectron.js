import { invoke } from '@tauri-apps/api/core'
import { api as httpApi } from '@/api/client'

// Tauri 桌面调用的统一入口。isElectron 是 isDesktop 的兼容名称。

const isElectron = typeof window !== 'undefined' && !!window.__TAURI_INTERNALS__
const isDesktop = isElectron

function toPlainObject(value) {
  return value == null ? value : JSON.parse(JSON.stringify(value))
}

// 默认值初始化不能等待异步 invoke，先按 UA 判断平台。
function detectPlatformSync() {
  if (typeof navigator === 'undefined') return 'web'
  const ua = navigator.userAgent
  if (ua.includes('Win')) return 'win32'
  if (ua.includes('Mac')) return 'darwin'
  if (ua.includes('Linux')) return 'linux'
  return 'web'
}

const channelUnlisteners = new Map()
// 每个通道的「清空代次」：listen 是异步的，注册尚未完成时被 removeAllListeners 清空，
// 完成后若代次已变就立即注销，否则这个监听会漏网（卸载后仍在回调、重挂载后重复回调）
const channelGenerations = new Map()

async function addChannelListener(channel, callback) {
  if (!isDesktop) return
  const generation = channelGenerations.get(channel) || 0
  const { listen } = await import('@tauri-apps/api/event')
  const unlisten = await listen(channel, (event) => callback(event.payload))
  if ((channelGenerations.get(channel) || 0) !== generation) {
    unlisten()
    return
  }
  if (!channelUnlisteners.has(channel)) {
    channelUnlisteners.set(channel, new Set())
  }
  channelUnlisteners.get(channel).add(unlisten)
}

async function removeAllChannelListeners(channel) {
  channelGenerations.set(channel, (channelGenerations.get(channel) || 0) + 1)
  const set = channelUnlisteners.get(channel)
  if (!set) return
  for (const unlisten of set) {
    try {
      await unlisten()
    } catch (error) {
      console.warn('[Desktop] Failed to unlisten channel:', channel, error)
    }
  }
  channelUnlisteners.delete(channel)
}

export function useElectron() {
  function debugLog(scope, message, details) {
    if (isDesktop) {
      void invoke('debug_log', { scope, message, details: toPlainObject(details) }).catch(() => {})
    }
  }

  const api = {
    getRecords: (params) => httpApi.getRecords(params),
    searchRecords: (params) => httpApi.searchRecords(params),
    getUsageStats: (range) => httpApi.getUsageStats(range),
    getRecord: (id) => httpApi.getRecord(id),
    updateRecord: (id, data) => httpApi.updateRecord(id, data),
    deleteRecord: (id) => httpApi.deleteRecord(id),
    optimizeRecord: (id) => httpApi.optimizeRecord(id),
    optimizeRecordStream: (id, options) => httpApi.optimizeRecordStream(id, options),
    cancelOptimizeRecord: (id) => httpApi.cancelOptimizeRecord(id),
    retranscribeRecord: (id, provider) => httpApi.retranscribeRecord(id, provider),
    exportRecord: (id, format) => httpApi.exportRecord(id, format),
    getRecordsExportUrl: (options) => httpApi.getRecordsExportUrl(options),
    getRecordAudio: (id) => httpApi.getRecordAudio(id),
    getHealth: () => httpApi.getHealth(),
    getAsrCredentialCheck: (provider) => httpApi.getAsrCredentialCheck(provider),
    checkAsrCredential: (provider) => httpApi.checkAsrCredential(provider),
    getAsrEngines: () => httpApi.getAsrEngines(),
    getStorageUsage: (refresh) => httpApi.getStorageUsage(refresh),
    clearOrphanAudio: () => httpApi.clearOrphanAudio(),
    getStreamingServiceStatus: () => httpApi.getStreamingServiceStatus(),
    startStreamingService: (waitUntilReady = true) => httpApi.startStreamingService(waitUntilReady),
    stopStreamingService: () => httpApi.stopStreamingService(),
    getClipboardItems: (params) => httpApi.getClipboardItems(params),
    getClipboardStats: () => httpApi.getClipboardStats(),
    updateClipboardItem: (id, data) => httpApi.updateClipboardItem(id, data),
    deleteClipboardItem: (id) => httpApi.deleteClipboardItem(id),
    deleteClipboardItems: (ids) => httpApi.deleteClipboardItems(ids),
    clearClipboardHistory: () => httpApi.clearClipboardHistory(),
    getModels: () => httpApi.getModels(),
    downloadModel: (id, source) => httpApi.downloadModel(id, source),
    getModelJob: (jobId) => httpApi.getModelJob(jobId),
    cancelModelJob: (jobId) => httpApi.cancelModelJob(jobId),
    deleteModel: (id) => httpApi.deleteModel(id),
    getSettings: () => httpApi.getSettings(),
    saveSettings: (settings) => httpApi.saveSettings(settings),
    // LLM v2（供应商档案 + 模型条目）
    getLLMState: () => httpApi.getLLMState(),
    getLLMProviders: () => httpApi.getLLMProviders(),
    createLLMProfile: (payload) => httpApi.createLLMProfile(payload),
    updateLLMProfile: (id, payload) => httpApi.updateLLMProfile(id, payload),
    deleteLLMProfile: (id) => httpApi.deleteLLMProfile(id),
    verifyLLMProfile: (id) => httpApi.verifyLLMProfile(id),
    getLLMRemoteModels: (id) => httpApi.getLLMRemoteModels(id),
    verifyLLMDraft: (payload) => httpApi.verifyLLMDraft(payload),
    createLLMModels: (items) => httpApi.createLLMModels(items),
    updateLLMModel: (id, payload) => httpApi.updateLLMModel(id, payload),
    deleteLLMModel: (id) => httpApi.deleteLLMModel(id),
    verifyLLMModel: (id) => httpApi.verifyLLMModel(id),
    activateLLMModel: (id) => httpApi.activateLLMModel(id),
    getPresets: () => httpApi.getPresets(),
    setDefaultPreset: (id) => httpApi.setDefaultPreset(id),
    createPreset: (payload) => httpApi.createPreset(payload),
    updatePreset: (id, payload) => httpApi.updatePreset(id, payload),
    deletePreset: (id) => httpApi.deletePreset(id)
  }

  const windowControl = {
    minimize: () => isDesktop && void invoke('window_minimize'),
    maximize: () => isDesktop && void invoke('window_toggle_maximize'),
    close: () => isDesktop && void invoke('window_close')
  }

  const tray = {
    setIcon: (iconType) => isDesktop && void invoke('set_tray_icon', { iconType }),
    updateMenu: () => isDesktop && void invoke('update_tray_menu')
  }

  const clipboard = {
    writeText: async (text) => {
      if (isDesktop) {
        try {
          const result = await invoke('write_clipboard_text', { text })
          if (result !== false) {
            return true
          }
        } catch (error) {
          console.error('[Clipboard] Tauri clipboard write failed:', error)
        }
      }

      if (globalThis.navigator?.clipboard?.writeText) {
        await globalThis.navigator.clipboard.writeText(text)
        return true
      }

      throw new Error('Clipboard API unavailable')
    },
    writeImage: async (payload) => {
      if (isDesktop) {
        const result = await invoke('write_clipboard_image', { payload: toPlainObject(payload) })
        if (result !== false) {
          return true
        }
      }

      throw new Error('Image clipboard API unavailable')
    }
  }

  // 剪贴板悬浮框（clipboard-panel 窗口用）：条目由页面写进剪贴板，收起 / 还焦点 / 模拟粘贴在 Rust 侧
  const clipboardPanel = {
    getContext: () => (isDesktop ? invoke('get_clipboard_panel_context') : Promise.resolve({ enter_action: 'paste', hotkey_display: '' })),
    hide: () => (isDesktop ? invoke('hide_clipboard_panel') : Promise.resolve()),
    finish: (paste) => (isDesktop ? invoke('clipboard_panel_finish', { paste: Boolean(paste) }) : Promise.resolve()),
    // 拖动调整面板尺寸（逻辑像素）；save 时记进设置，返回夹取后的实际尺寸
    resize: (width, height, save = false) => (isDesktop ? invoke('clipboard_panel_resize', { width, height, save }) : Promise.resolve(null)),
    resetSize: () => (isDesktop ? invoke('clipboard_panel_reset_size') : Promise.resolve()),
    // 上下拖动：离屏幕底边的距离（逻辑像素）；save 时记进设置，返回夹取后的实际距离
    move: (bottomOffset, save = false) => (isDesktop ? invoke('clipboard_panel_move', { bottomOffset, save }) : Promise.resolve(null)),
    resetPosition: () => (isDesktop ? invoke('clipboard_panel_reset_position') : Promise.resolve()),
    onShow: (callback) => void addChannelListener('clipboard-panel:show', callback)
  }

  // 材料入口只能提供内容，写回目标由 Rust 在用户主动读取选区时记录。
  const assistant = {
    open: (payload = {}) => isDesktop
      ? invoke('assistant_open', { payload: toPlainObject(payload) })
      : Promise.reject(new Error('请在桌面版中打开文字助手')),
    readClipboard: () => isDesktop ? invoke('assistant_read_clipboard') : Promise.resolve('')
  }

  // 翻译悬浮窗（translate-panel 窗口用）：位置、焦点、收起都在 Rust 侧，页面只管内容
  const translatePanel = {
    output: (id, action, text) => isDesktop
      ? invoke('assistant_output', { id, action, text })
      : Promise.reject(new Error('请在桌面版中输出结果')),
    // 当前会话：{ id, kind, text, mode, source_lang, target_lang, explain_lang, model_id, pinned } 或 null
    getSession: () => (isDesktop ? invoke('get_translate_session') : Promise.resolve(null)),
    close: () => (isDesktop ? invoke('translate_panel_close') : Promise.resolve()),
    // 用户点了输入框或选了字：窗口这时才接收键盘焦点
    focus: () => (isDesktop ? invoke('translate_panel_focus') : Promise.resolve()),
    pin: (pinned) => (isDesktop ? invoke('translate_panel_pin', { pinned: Boolean(pinned) }) : Promise.resolve()),
    // edges 为 null 移动窗口，否则 { left, right, top, bottom } 调整尺寸；位移由 Rust 按系统光标算
    dragStart: (edges = null) => (isDesktop ? invoke('translate_panel_drag_start', { edges }) : Promise.resolve()),
    drag: (done = false) => (isDesktop ? invoke('translate_panel_drag', { done }) : Promise.resolve()),
    // 设置页：{ width, height, default_width, default_height, moved }
    getLayout: () => (isDesktop ? invoke('get_translate_panel_layout') : Promise.resolve(null)),
    resetSize: () => (isDesktop ? invoke('translate_panel_reset_size') : Promise.resolve()),
    resetPosition: () => (isDesktop ? invoke('translate_panel_reset_position') : Promise.resolve()),
    // 光标在页面里的位置 [x, y]（CSS px），移出窗口为 null：窗口不在前台时 :hover 不可靠
    onPointer: (callback) => void addChannelListener('translate-panel:pointer', callback),
    onOpen: (callback) => void addChannelListener('translate-panel:open', callback),
    onClose: (callback) => void addChannelListener('translate-panel:close', callback)
  }

  // 划词图标（translate-icon 窗口用）：view = { kind: 'icon', side, toolbar, skills } | { kind: 'notice', text } | null
  const translateIcon = {
    getView: () => (isDesktop ? invoke('get_translate_icon_view') : Promise.resolve(null)),
    rendered: (sequence, visible, hasBox) => isDesktop
      ? invoke('translate_icon_rendered', { sequence, visible, hasBox })
      : Promise.resolve(),
    onIndex: (callback) => void addChannelListener('translate-icon:index', callback),
    click: (skill, sequence) => (isDesktop ? invoke('translate_icon_click', { skill, sequence }) : Promise.resolve()),
    onView: (callback) => void addChannelListener('translate-icon:view', callback),
    onHover: (callback) => void addChannelListener('translate-icon:hover', callback)
  }

  // 正在运行、有界面的应用（设置页「排除的应用」）：[{ id, name }]
  async function listRunningApps() {
    if (!isDesktop) return []
    return invoke('list_running_apps')
  }

  // 其他窗口里的「去设置」：唤起主窗口并跳到设置页指定分页
  async function openMainSettings(section = '') {
    if (!isDesktop) return
    return invoke('open_main_settings', { section: section || null })
  }

  function onPasteText(callback) {
    void addChannelListener('paste-text', callback)
  }

  function onNavigateSettings(callback) {
    void addChannelListener('navigate:settings', callback)
  }

  /** 默认优化预设在桌面端被切换（快捷键 / 托盘）：payload { default_preset_id, name } */
  function onDefaultPresetChanged(callback) {
    void addChannelListener('settings:default-preset', callback)
  }

  function onClipboardChanged(callback) {
    void addChannelListener('clipboard:changed', callback)
  }

  /** 应用内更新包已在后台下好（多为自动下载）：payload { version } */
  function onUpdateReady(callback) {
    void addChannelListener('update:ready', callback)
  }

  // 原生录音（Tauri）：采集/识别/落库/粘贴都在 Rust 录音 Actor，前端只发指令与订阅状态
  const recording = {
    start: () => (isDesktop ? invoke('recording_start') : Promise.resolve()),
    stop: () => (isDesktop ? invoke('recording_stop') : Promise.resolve()),
    cancel: () => (isDesktop ? invoke('recording_cancel') : Promise.resolve()),
    getState: () => (isDesktop ? invoke('recording_get_state') : Promise.resolve({ phase: 'idle' })),
    onState: (callback) => void addChannelListener('recording:state', callback),
    onPartial: (callback) => void addChannelListener('recording:partial', callback),
    onLevel: (callback) => void addChannelListener('recording:level', callback),
    // 自动优化增量 { record_id, text }
    onOptimization: (callback) => void addChannelListener('recording:optimization', callback),
    // 已转后台的上一段优化结束 { record, optimized, cancelled, error, message }
    onBackgroundOptimization: (callback) => void addChannelListener('recording:background-optimization', callback)
  }

  // 麦克风列表（Rust cpal 枚举，返回设备名数组）
  async function listAudioDevices() {
    if (!isDesktop) return []
    return invoke('list_audio_devices')
  }

  // 语音指令只在当前助手会话消费一次，监听注销不影响其他页面。
  function onAssistantVoice(callback) {
    if (!isDesktop) return () => {}
    let disposed = false
    let unlisten
    void import('@tauri-apps/api/event').then(({ listen }) =>
      listen('assistant:voice', ({ payload }) => {
        if (!disposed) callback(payload)
      })
    ).then((off) => {
      if (disposed) off()
      else unlisten = off
    })
    return () => {
      disposed = true
      unlisten?.()
    }
  }

  // 全局快捷键状态：{ enabled, error }
  async function getHotkeyStatus() {
    if (!isDesktop) return { enabled: false, error: null }
    return invoke('get_hotkey_status')
  }

  // 设置页「权限」：{ platform, items: [{ id, label, desc, state }] }（只查询，不触发授权弹窗）
  async function getPermissionStatus() {
    if (!isDesktop) return { platform: 'web', items: [] }
    return invoke('get_permission_status')
  }

  async function openPermissionSettings(id) {
    if (!isDesktop) return
    return invoke('open_permission_settings', { id })
  }

  // macOS 更新后首次启动的权限引导：{ show, previous_version, current_version, items }（浏览器模式没有）
  async function getUpdatePermissionNotice() {
    if (!isDesktop) return null
    return invoke('get_update_permission_notice')
  }

  // 关掉更新后的权限引导（本次启动内不再提示）
  async function dismissUpdatePermissionNotice() {
    if (!isDesktop) return
    return invoke('dismiss_update_permission_notice')
  }

  // 设置页「诊断」「关于」：{ version, data_dir, log_file, prompts_dir, backend_port }
  async function getAppInfo() {
    if (!isDesktop) return null
    return invoke('get_app_info')
  }

  // 在文件管理器中显示：kind = 'data' | 'log' | 'update'（已下载的更新安装包）
  async function revealAppPath(kind) {
    if (!isDesktop) return
    return invoke('reveal_app_path', { kind })
  }

  function removeAllListeners(channel) {
    void removeAllChannelListeners(channel)
  }

  async function syncInputSettings(settings) {
    if (!isDesktop) {
      return { success: false, error: 'Desktop settings sync unavailable' }
    }
    return invoke('sync_input_settings', { payload: toPlainObject(settings) })
  }

  async function syncDesktopSettings(settings) {
    if (!isDesktop) {
      return { success: false, error: 'Desktop settings sync unavailable' }
    }
    return invoke('sync_desktop_settings', { payload: toPlainObject(settings) })
  }

  async function getDesktopSettings() {
    if (!isDesktop) {
      return null
    }
    return invoke('get_desktop_settings')
  }

  async function saveDesktopSettings(settings) {
    if (!isDesktop) {
      return { success: false, error: 'Desktop settings sync unavailable' }
    }
    return invoke('save_desktop_settings', { payload: toPlainObject(settings) })
  }

  // 「转文字」页：系统文件对话框（可多选）；取消或浏览器环境返回 []
  async function openMediaFiles() {
    if (!isDesktop) return []
    return (await invoke('open_media_files')) || []
  }

  // 设置 → 诊断：备份保存 / 选择恢复文件（Rust 侧系统对话框）；取消返回 null
  async function chooseBackupExportPath() {
    if (!isDesktop) return null
    return invoke('choose_backup_export_path')
  }

  async function chooseBackupImportPath() {
    if (!isDesktop) return null
    return invoke('choose_backup_import_path')
  }

  async function restartApp() {
    if (!isDesktop) return
    return invoke('restart_app')
  }

  // 设置页：系统目录选择对话框（模型目录仅在重启后生效）
  async function openModelsDirectory() {
    if (!isDesktop) return null
    return invoke('open_models_directory')
  }

  // 「转文字」页：把用户选择 / 拖入 / 手动确认的本地文件登记进界面白名单。
  // 数据面已改为只认令牌，这里只用于界面内防误操作，不作为 /api/transcribe 的门槛。
  async function allowTranscribePath(path) {
    if (!isDesktop) return ''
    return invoke('allow_transcribe_path', { path })
  }

  // 原生拖放：callback({ type: 'enter' | 'over' | 'leave' | 'drop', paths })；返回注销函数
  async function onFileDrop(callback) {
    if (!isDesktop) return () => {}
    const { getCurrentWebview } = await import('@tauri-apps/api/webview')
    return getCurrentWebview().onDragDropEvent((event) => {
      callback({ type: event.payload.type, paths: event.payload.paths || [] })
    })
  }

  return {
    isElectron,
    isDesktop,
    api,
    windowControl,
    tray,
    clipboard,
    clipboardPanel,
    assistant,
    translatePanel,
    translateIcon,
    listRunningApps,
    getSelectionDiagnostics: () => isDesktop ? invoke('get_selection_diagnostics') : Promise.resolve(null),
    openMainSettings,
    recording,
    listAudioDevices,
    startAssistantVoice: () => isDesktop ? invoke('start_assistant_voice') : Promise.reject(new Error('语音指令需要桌面应用')),
    stopAssistantVoice: () => isDesktop ? invoke('stop_assistant_voice') : Promise.resolve(),
    cancelAssistantVoice: () => isDesktop ? invoke('cancel_assistant_voice') : Promise.resolve(),
    getAssistantVoiceState: () => isDesktop ? invoke('get_assistant_voice_state') : Promise.resolve({ phase: 'idle', message: '' }),
    onAssistantVoice,
    setHotkeyCapture: (active) => isDesktop ? invoke('set_hotkey_capture', { active }) : Promise.resolve(),
    getHotkeyStatus,
    getPermissionStatus,
    openPermissionSettings,
    getUpdatePermissionNotice,
    dismissUpdatePermissionNotice,
    getAppInfo,
    revealAppPath,
    onUpdateReady,
    onPasteText,
    onNavigateSettings,
    onDefaultPresetChanged,
    onClipboardChanged,
    onFileDrop,
    debugLog,
    removeAllListeners,
    syncInputSettings,
    syncDesktopSettings,
    getDesktopSettings,
    saveDesktopSettings,
    openMediaFiles,
    chooseBackupExportPath,
    chooseBackupImportPath,
    openModelsDirectory,
    restartApp,
    allowTranscribePath,
    platform: detectPlatformSync()
  }
}
