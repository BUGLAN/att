/**
 * HTTP API client
 * 访问内嵌 axum 数据面，不经过 IPC 中转。
 */
import { createNdjsonParser } from '@/utils/ndjson.mjs'
import { buildRecordsExportQuery } from '@/utils/exportDownload.mjs'

let backendPort = null
// Tauri 注入的端口是「本次启动的权威值」：网络错误后重解析时优先复用，
// 避免把正确端口丢掉、退回到探测默认值（Rust 回退随机端口时探测必然失败）。
let injectedPortCache = null
// 数据面令牌：Tauri 每次启动生成并通过 initialization_script 注入；注入缺失时走 invoke 兜底。
let backendToken = null
let injectedTokenCache = null

// Rust 数据面的首选固定端口（app 侧同值）；被占用时 Rust 会回退随机端口，
// 此时以注入值为准。这里保留探测兜底，避免「注入失败 + invoke 失败」时整站瘫痪。
const PREFERRED_BACKEND_PORT = 17890

async function probeHealth(port, timeoutMs = 900) {
  try {
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), timeoutMs)
    const response = await fetch(`http://127.0.0.1:${port}/api/health`, {
      signal: controller.signal
    })
    clearTimeout(timer)
    return response.ok
  } catch (error) {
    return false
  }
}

async function getBackendPort() {
  if (backendPort) {
    return backendPort
  }

  // ① Tauri 注入（initialization_script 在页面脚本前写入，最可靠）
  if (!injectedPortCache && typeof window !== 'undefined') {
    const injected = window.__ATT_BACKEND_PORT__
    if (typeof injected === 'number' && injected > 0) {
      injectedPortCache = injected
      console.info('[API] 后端端口:', injected, '（Tauri 注入）')
    }
  }
  if (injectedPortCache) {
    backendPort = injectedPortCache
    return backendPort
  }

  // ② Tauri invoke（注入缺失时的兜底）
  if (typeof window !== 'undefined' && window.__TAURI_INTERNALS__) {
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      const port = await invoke('get_backend_port')
      if (typeof port === 'number' && port > 0) {
        backendPort = port
        console.info('[API] 后端端口:', backendPort, '（invoke）')
        return backendPort
      }
    } catch (error) {
      console.warn('[API] 通过 invoke 获取后端端口失败:', error)
    }
  }

  // ③ 探测兜底：只认当前 Rust 数据面的固定端口
  if (await probeHealth(PREFERRED_BACKEND_PORT)) {
    backendPort = PREFERRED_BACKEND_PORT
    console.info('[API] 后端端口:', backendPort, '（健康探测命中）')
    return backendPort
  }

  backendPort = PREFERRED_BACKEND_PORT
  console.warn('[API] 后端端口探测失败，使用默认值:', backendPort)
  return backendPort
}

export async function getBackendToken() {
  if (backendToken) {
    return backendToken
  }

  if (!injectedTokenCache && typeof window !== 'undefined') {
    const injected = window.__ATT_BACKEND_TOKEN__
    if (typeof injected === 'string' && injected) {
      injectedTokenCache = injected
    }
  }
  if (injectedTokenCache) {
    backendToken = injectedTokenCache
    return backendToken
  }

  if (typeof window !== 'undefined' && window.__TAURI_INTERNALS__) {
    try {
      const { invoke } = await import('@tauri-apps/api/core')
      const token = await invoke('get_backend_token')
      if (typeof token === 'string' && token) {
        backendToken = token
        return backendToken
      }
    } catch (error) {
      console.warn('[API] 通过 invoke 获取数据面令牌失败:', error)
    }
  }

  return ''
}

export async function getBaseUrl() {
  const port = await getBackendPort()
  return `http://127.0.0.1:${port}/api`
}

// <audio>/<img>/下载链接带不了请求头：把令牌拼进查询串，中间件同样接受 GET/HEAD 的 ?token=
function appendToken(url, token) {
  if (!token) {
    return url
  }
  return `${url}${url.includes('?') ? '&' : '?'}token=${encodeURIComponent(token)}`
}

// 默认请求超时：普通 CRUD 30s；慢接口（LLM 优化 / 连接测试）单独放宽
const DEFAULT_TIMEOUT_MS = 30000
const SLOW_TIMEOUT_MS = 180000
// 文件转写同步请求的读取超时：契约约定短文件给 15 分钟；更长的文件后端直接 202
const TRANSCRIBE_SYNC_TIMEOUT_MS = 15 * 60 * 1000
// 划词翻译的总上限：真正的超时由后端按模型设置和字数控制（最长 600 秒），这里只防永久挂起
const TRANSLATE_TIMEOUT_MS = 11 * 60 * 1000
// 备份 / 恢复可能包含几百 MB 录音：给足读写时间，超时只防永久卡死
const BACKUP_TIMEOUT_MS = 30 * 60 * 1000

/**
 * 从错误响应体里提取可读的中文错误信息。
 * FastAPI 的 422 校验错误里 detail 是对象数组，直接 new Error(detail) 会得到 "[object Object]"。
 */
function extractErrorMessage(errorData, response) {
  const detail = errorData?.detail

  if (typeof detail === 'string' && detail) {
    return detail
  }

  if (Array.isArray(detail)) {
    const parts = detail
      .map((item) => {
        if (typeof item === 'string') {
          return item
        }

        const location = Array.isArray(item?.loc)
          ? item.loc.filter((segment) => segment !== 'body').join('.')
          : ''
        const message = item?.msg || ''

        if (location && message) {
          return `${location}: ${message}`
        }
        return message
      })
      .filter(Boolean)

    if (parts.length) {
      return parts.join('；')
    }
  }

  if (detail && typeof detail === 'object') {
    return detail.message || JSON.stringify(detail)
  }

  if (typeof errorData?.message === 'string' && errorData.message) {
    return errorData.message
  }

  return `HTTP ${response.status}: ${response.statusText}`
}

async function request(method, endpoint, options = {}) {
  const baseUrl = await getBaseUrl()
  const token = await getBackendToken()
  const url = `${baseUrl}${endpoint}`
  const timeout = options.timeout ?? DEFAULT_TIMEOUT_MS
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeout)

  const fetchOptions = {
    method,
    headers: {
      'Content-Type': 'application/json',
      ...options.headers,
      ...(token ? { 'X-ATT-Token': token } : {})
    },
    signal: controller.signal
  }

  if (options.body && method !== 'GET') {
    fetchOptions.body = JSON.stringify(options.body)
  }

  let response
  try {
    response = await fetch(url, fetchOptions)
  } catch (error) {
    if (error?.name === 'AbortError') {
      throw new Error(`请求超时（超过 ${Math.round(timeout / 1000)} 秒未响应）`)
    }
    // 打印真实 URL 便于排障（早期实机验收时靠这条日志定位端口/CORS 问题）
    console.error(`[API] 请求失败 ${method} ${url}:`, error)
    // 清掉缓存端口，下次调用重新解析（注入值会在 injectedPortCache 里保留优先级）
    backendPort = null
    throw new Error(`无法连接后端服务：${error?.message || error}`)
  } finally {
    clearTimeout(timer)
  }

  if (!response.ok) {
    let errorData = null
    let errorMessage

    try {
      errorData = await response.json()
      errorMessage = extractErrorMessage(errorData, response)
    } catch (error) {
      // 解析失败时回退到状态码文案
      errorMessage = `HTTP ${response.status}: ${response.statusText}`
    }

    console.error(`[API] 响应错误 ${method} ${url} → ${response.status}: ${errorMessage}`)
    const error = new Error(errorMessage)
    // 保留原始状态码与 detail（409 冲突 / structured detail 的调用方需要自行分支）
    error.status = response.status
    error.detail = errorData?.detail
    const retryAfter = Number(response.headers.get('Retry-After'))
    if (Number.isFinite(retryAfter) && retryAfter >= 0) {
      error.retryAfter = retryAfter
    }
    throw error
  }

  return response.json()
}

/** GET 二进制资源：与普通请求共用端口、令牌、超时和错误文案。 */
async function requestBlob(endpoint, options = {}) {
  const baseUrl = await getBaseUrl()
  const token = await getBackendToken()
  const url = appendToken(`${baseUrl}${endpoint}`, token)
  const timeout = options.timeout ?? DEFAULT_TIMEOUT_MS
  const controller = new AbortController()
  const timer = setTimeout(() => controller.abort(), timeout)

  try {
    const response = await fetch(url, {
      method: 'GET',
      headers: options.headers || {},
      signal: controller.signal
    })
    if (!response.ok) {
      const error = new Error(`HTTP ${response.status}: ${response.statusText}`)
      error.status = response.status
      throw error
    }
    return await response.blob()
  } catch (error) {
    if (error?.name === 'AbortError') {
      throw new Error(`请求超时（超过 ${Math.round(timeout / 1000)} 秒未响应）`)
    }
    if (error?.status) throw error
    // 二进制地址会把访问令牌拼在查询串里，日志只留不含 token 的接口路径。
    console.error(`[API] 请求失败 GET ${endpoint}:`, error)
    backendPort = null
    throw new Error(`无法连接后端服务：${error?.message || error}`)
  } finally {
    clearTimeout(timer)
  }
}

export async function fetchClipboardImageBlob(id, version = '', kind = 'thumbnail') {
  const resource = kind === 'image' ? 'image' : 'thumbnail'
  const suffix = version ? `?v=${encodeURIComponent(version)}` : ''
  return requestBlob(`/clipboard/items/${encodeURIComponent(id)}/${resource}${suffix}`)
}

/**
 * 读取 NDJSON 流式响应：每行一个 JSON 事件，边读边回调。
 * 返回 { eventCount }，供调用方判断是否已经收到过增量（决定能否安全降级）。
 */
async function streamNdjson(endpoint, options = {}) {
  const baseUrl = await getBaseUrl()
  const token = await getBackendToken()
  const url = `${baseUrl}${endpoint}`
  const timeout = options.timeout ?? SLOW_TIMEOUT_MS
  const controller = new AbortController()
  let timedOut = false
  const timer = setTimeout(() => {
    timedOut = true
    controller.abort()
  }, timeout)

  const externalSignal = options.signal
  const onExternalAbort = () => controller.abort()
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort()
    } else {
      externalSignal.addEventListener('abort', onExternalAbort, { once: true })
    }
  }

  let eventCount = 0
  const onEvent = options.onEvent
  const parser = createNdjsonParser((event) => {
    eventCount += 1
    if (typeof onEvent === 'function') {
      onEvent(event)
    }
  })

  let response
  try {
    response = await fetch(url, {
      method: options.method || 'POST',
      headers: {
        'Content-Type': 'application/json',
        ...options.headers,
        ...(token ? { 'X-ATT-Token': token } : {})
      },
      body: options.body ? JSON.stringify(options.body) : undefined,
      signal: controller.signal
    })

    if (!response.ok) {
      let errorData = null
      let errorMessage = `HTTP ${response.status}: ${response.statusText}`
      try {
        errorData = await response.json()
        errorMessage = extractErrorMessage(errorData, response)
      } catch (error) {
        // 解析失败时保留状态码文案
      }
      const httpError = new Error(errorMessage)
      httpError.status = response.status
      httpError.detail = errorData?.detail
      throw httpError
    }

    if (!response.body) {
      throw new Error('当前环境不支持流式读取（response.body 为空）')
    }

    const reader = response.body.getReader()
    const decoder = new TextDecoder()
    try {
      while (true) {
        const { done, value } = await reader.read()
        if (done) {
          break
        }
        parser.push(decoder.decode(value, { stream: true }))
      }
      parser.push(decoder.decode())
      parser.flush()
    } finally {
      reader.releaseLock()
    }
  } catch (error) {
    if (error?.name === 'AbortError') {
      if (timedOut) {
        throw new Error(`流式请求超时（超过 ${Math.round(timeout / 1000)} 秒未完成）`)
      }
      const cancelled = new Error('已取消')
      cancelled.name = 'AbortError'
      cancelled.cancelled = true
      throw cancelled
    }

    if (error?.status) {
      throw error
    }

    if (error?.name === 'SyntaxError') {
      throw new Error(`流式响应解析失败：${error.message}`)
    }

    throw new Error(`流式连接中断：${error?.message || error}`)
  } finally {
    clearTimeout(timer)
    if (externalSignal) {
      externalSignal.removeEventListener('abort', onExternalAbort)
    }
  }

  return { eventCount }
}

export const api = {
  getRecords(params = {}) {
    const searchParams = new URLSearchParams()

    if (params.limit) searchParams.set('limit', String(params.limit))
    if (params.offset) searchParams.set('offset', String(params.offset))
    if (params.status) searchParams.set('status', params.status)
    if (params.with_total) searchParams.set('with_total', 'true')

    const query = searchParams.toString()
    return request('GET', `/records${query ? `?${query}` : ''}`)
  },
  async searchRecords(params = {}) {
    const searchParams = new URLSearchParams()

    if (params.q) searchParams.set('q', params.q)
    if (params.search_type) searchParams.set('search_type', params.search_type)
    if (params.favorite_only) searchParams.set('favorite_only', 'true')
    if (params.page) searchParams.set('page', String(params.page))
    if (params.page_size) searchParams.set('page_size', String(params.page_size))
    // 状态与本地日期筛选（YYYY-MM-DD，含两端）
    if (params.status) searchParams.set('status', params.status)
    if (params.date_from) searchParams.set('date_from', params.date_from)
    if (params.date_to) searchParams.set('date_to', params.date_to)
    // source=file：只要「转文字」页文件转写的记录
    if (params.source) searchParams.set('source', params.source)

    const query = searchParams.toString()
    return request('GET', `/records/search${query ? `?${query}` : ''}`)
  },
  // 用量统计（按本机日期汇总）：{ range, from, to, today, total, days: [{ date, count, duration, chars, tokens }] }
  getUsageStats: (range = '7d') => request('GET', `/stats?range=${encodeURIComponent(range)}`),
  getRecord: (id) => request('GET', `/records/${id}`),
  updateRecord: (id, data) => request('PUT', `/records/${id}`, { body: data }),
  deleteRecord: (id) => request('DELETE', `/records/${id}`),
  optimizeRecord: (id) => request('POST', `/records/${id}/optimize`, { timeout: SLOW_TIMEOUT_MS }),
  optimizeRecordStream: (id, options = {}) => streamNdjson(`/records/${id}/optimize/stream`, {
    ...options,
    method: 'POST',
    timeout: options.timeout ?? SLOW_TIMEOUT_MS
  }),
  cancelOptimizeRecord: (id) => request('POST', `/records/${id}/optimize/cancel`, { timeout: 10000 }),
  // 重新识别：受理后 202 返回置为 transcribing 的记录，识别在后台跑，用 getRecord 轮询结果；
  // provider 为空用当前设置的引擎
  retranscribeRecord: (id, provider = '') => request('POST', `/records/${id}/retranscribe`, {
    body: provider ? { provider } : {}
  }),

  async getClipboardItems(params = {}) {
    const searchParams = new URLSearchParams()

    if (params.query) {
      searchParams.set('query', params.query)
    }
    if (params.item_type) {
      searchParams.set('item_type', params.item_type)
    }
    if (params.favorite_only) {
      searchParams.set('favorite_only', 'true')
    }
    if (params.pinned_only) {
      searchParams.set('pinned_only', 'true')
    }
    if (params.limit) {
      searchParams.set('limit', String(params.limit))
    }
    // 分段加载：offset 跳过前若干条；with_total 时返回 { items, total }
    if (params.offset) {
      searchParams.set('offset', String(params.offset))
    }
    if (params.with_total) {
      searchParams.set('with_total', 'true')
    }

    const query = searchParams.toString()
    return request('GET', `/clipboard/items${query ? `?${query}` : ''}`)
  },
  getClipboardStats: () => request('GET', '/clipboard/stats'),
  async getClipboardItemImageUrl(id, version = '') {
    const baseUrl = await getBaseUrl()
    const token = await getBackendToken()
    const suffix = version ? `?v=${encodeURIComponent(version)}` : ''
    return appendToken(`${baseUrl}/clipboard/items/${id}/image${suffix}`, token)
  },
  // 缩略图（长边不超过 560px）：卡片 / 悬停预览用，原图留给查看大图
  async getClipboardItemThumbnailUrl(id, version = '') {
    const baseUrl = await getBaseUrl()
    const token = await getBackendToken()
    const suffix = version ? `?v=${encodeURIComponent(version)}` : ''
    return appendToken(`${baseUrl}/clipboard/items/${id}/thumbnail${suffix}`, token)
  },
  fetchClipboardImageBlob: (id, version = '', kind = 'thumbnail') => fetchClipboardImageBlob(id, version, kind),
  updateClipboardItem: (id, data) => request('PUT', `/clipboard/items/${id}`, { body: data }),
  deleteClipboardItem: (id) => request('DELETE', `/clipboard/items/${id}`),
  // 批量删除 / 清空历史（置顶与收藏保留）：连同不再被引用的图片一起删，返回 { deleted, kept? }
  deleteClipboardItems: (ids) => request('DELETE', '/clipboard/items', { body: { ids } }),
  clearClipboardHistory: () => request('DELETE', '/clipboard/items', { body: { all: true } }),

  async exportRecord(id, format = 'txt') {
    const baseUrl = await getBaseUrl()
    const token = await getBackendToken()
    return appendToken(`${baseUrl}/records/${id}/export?format=${format}`, token)
  },

  // 批量导出的下载地址：选中的 ids 或筛选条件（与 searchRecords 同名参数）二选一；
  // 走 GET + ?token=，与单条导出同一种下载方式
  async getRecordsExportUrl(options = {}) {
    const baseUrl = await getBaseUrl()
    const token = await getBackendToken()
    return appendToken(`${baseUrl}/records/export?${buildRecordsExportQuery(options)}`, token)
  },

  async getRecordAudio(id) {
    const baseUrl = await getBaseUrl()
    const token = await getBackendToken()
    return appendToken(`${baseUrl}/records/${id}/audio`, token)
  },

  // 本地文件转写：短文件同步 200；长文件或 async_job 202 {job_id}，再用 getTranscribeJob 轮询、cancelTranscribeJob 取消
  transcribeFile: (payload) => request('POST', '/transcribe', {
    body: payload,
    timeout: TRANSCRIBE_SYNC_TIMEOUT_MS
  }),
  getTranscribeJob: (jobId) => request('GET', `/transcribe/jobs/${encodeURIComponent(jobId)}`),
  cancelTranscribeJob: (jobId) => request('POST', `/transcribe/jobs/${encodeURIComponent(jobId)}/cancel`),

  getSettings: () => request('GET', '/settings'),
  saveSettings: (settings) => request('PUT', '/settings', { body: settings }),
  // 设置 → 诊断 →「外部 API」显式显示 / 复制持久令牌时读取明文；响应不缓存、不进普通设置
  revealApiToken: () => request('GET', '/settings/api-token'),
  getHealth: () => request('GET', '/health'),
  // 本地模型：清单 / 后台下载 / 进度 / 取消 / 删除（模型体积大，下载在数据面后台进行）
  getModels: () => request('GET', '/models'),
  downloadModel: (id, source) => request(
    'POST',
    `/models/${encodeURIComponent(id)}/download${source ? `?source=${encodeURIComponent(source)}` : ''}`
  ),
  getModelJob: (jobId) => request('GET', `/models/jobs/${encodeURIComponent(jobId)}`),
  cancelModelJob: (jobId) => request('POST', `/models/jobs/${encodeURIComponent(jobId)}/cancel`),
  deleteModel: (id) => request('DELETE', `/models/${encodeURIComponent(id)}`),
  // 在线识别引擎凭据验证：GET 取最近一次结论（不发网络请求），POST 立即验证（豆包握手约 1～2 秒）
  getAsrCredentialCheck: (provider) => request('GET', `/asr/credential-check?provider=${encodeURIComponent(provider)}`),
  checkAsrCredential: (provider) => request('POST', '/asr/credential-check', { body: { provider }, timeout: SLOW_TIMEOUT_MS }),
  // 全部识别引擎能不能用（凭据齐备 / 本地模型就位，不发网络请求）：{ current, engines: [{ provider, label, available, error }] }
  getAsrEngines: () => request('GET', '/asr/engines'),
  // 数据占用（缓存 1 分钟，refresh 时重新统计）：{ items: [{ key, label, path, files, bytes }], total_bytes, measured_at }
  getStorageUsage: (refresh = false) => request('GET', `/storage${refresh ? '?refresh=true' : ''}`, {
    timeout: SLOW_TIMEOUT_MS
  }),
  // 清空 audio/orphans/（迁移隔离的未认领录音）：{ deleted, bytes }
  clearOrphanAudio: () => request('POST', '/storage/orphans/clear', { timeout: SLOW_TIMEOUT_MS }),
  getStreamingServiceStatus: () => request('GET', '/model-service'),
  startStreamingService: (waitUntilReady = true) => request('POST', '/model-service/start', {
    timeout: SLOW_TIMEOUT_MS,
    body: {
      wait_until_ready: waitUntilReady
    }
  }),
  stopStreamingService: () => request('POST', '/model-service/stop'),

  // ===== LLM v2（供应商档案 + 模型条目）=====
  getLLMState: () => request('GET', '/llm/state'),
  getLLMProviders: () => request('GET', '/llm/providers'),
  createLLMProfile: (payload) => request('POST', '/llm/profiles', { body: payload }),
  updateLLMProfile: (id, payload) => request('PUT', `/llm/profiles/${id}`, { body: payload }),
  deleteLLMProfile: (id) => request('DELETE', `/llm/profiles/${id}`),
  verifyLLMProfile: (id) => request('POST', `/llm/profiles/${id}/verify`, { timeout: SLOW_TIMEOUT_MS }),
  getLLMRemoteModels: (id) => request('POST', `/llm/profiles/${id}/remote-models`, { timeout: SLOW_TIMEOUT_MS }),
  // 保存前验证：草稿密钥只在后端内存中用一次，不落盘
  verifyLLMDraft: (payload) => request('POST', '/llm/verify-draft', { body: payload, timeout: SLOW_TIMEOUT_MS }),
  createLLMModels: (items) => request('POST', '/llm/models', { body: { items } }),
  updateLLMModel: (id, payload) => request('PUT', `/llm/models/${id}`, { body: payload }),
  deleteLLMModel: (id) => request('DELETE', `/llm/models/${id}`),
  verifyLLMModel: (id) => request('POST', `/llm/models/${id}/verify`, { timeout: SLOW_TIMEOUT_MS }),
  activateLLMModel: (id) => request('POST', `/llm/models/${id}/activate`),
  // 助手会话只在悬浮窗内存中。停止或关闭时用 signal 同时终止后端请求。
  getAssistantConfig: () => request('GET', '/assistant/config'),
  updateAssistantSettings: (body) => request('PUT', '/assistant/config', { body }),
  streamAssistant: (body, options = {}) => streamNdjson('/assistant/stream', {
    ...options,
    body,
    timeout: TRANSLATE_TIMEOUT_MS
  }),
  // 划词翻译：译文 / 解读 / 追问的流式请求；signal 中止即放弃，后端随之停掉上游请求
  translateStream: (body, options = {}) => streamNdjson('/translate/stream', {
    ...options,
    body,
    timeout: TRANSLATE_TIMEOUT_MS
  }),
  // 检查更新（设置页「关于」）：检查失败也是 200，原因在 check.error；下载在后台进行，轮询 getUpdateStatus 看进度
  getUpdateStatus: () => request('GET', '/update'),
  checkForUpdates: () => request('POST', '/update/check'),
  // installer: true 改为下载完整安装包（应用内更新失败时的退路）
  downloadUpdate: ({ installer = false } = {}) => request('POST', '/update/download', { body: { installer } }),
  // 安装已下载的应用内更新包并重启：返回时状态为 installing，随后应用退出重启
  installUpdate: () => request('POST', '/update/install'),

  // 数据备份 / 恢复（设置 → 诊断）：路径由桌面端系统对话框选择
  exportBackup: (payload) => request('POST', '/backup/export', { body: payload, timeout: BACKUP_TIMEOUT_MS }),
  importBackup: (payload) => request('POST', '/backup/import', { body: payload, timeout: BACKUP_TIMEOUT_MS }),

  // 提示词预设：内置（prompts/*.txt，只读）+ 自定义（data/custom_prompts.json，可增删改）
  getPresets: () => request('GET', '/prompts'),
  setDefaultPreset: (id) => request('PUT', '/prompts/default', { body: { preset_id: id } }),
  createPreset: (payload) => request('POST', '/prompts', { body: payload }),
  updatePreset: (id, payload) => request('PUT', `/prompts/${encodeURIComponent(id)}`, { body: payload }),
  // 删除被选用的预设时后端会回退设置，响应里带回退后的 default_preset_id / rewrite_preset_id
  deletePreset: (id) => request('DELETE', `/prompts/${encodeURIComponent(id)}`)
}

export default api
