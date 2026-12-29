// 一次划词翻译的会话：译文 → 解读 → 追问，都是流式请求，同一时刻只有一条在跑。
//
// 不依赖 Vue 与 DOM：state 由调用方给（页面传 reactive 对象，单测传普通对象），请求函数也由调用方注入。
// 换选文字、重新翻译、关窗时旧请求立即中止；即使它晚到，也凭 run 序号认出来丢掉，不会盖住新内容。

/** 原文多长、多少行起默认折叠 */
const COLLAPSE_CHARS = 180
const COLLAPSE_LINES = 3
/** 短于这么长、没有换行的原文按词条排版 */
const TERM_CHARS = 60
const TERM_WORDS = 5

/** 一段流式内容。status：idle 未开始 · streaming · done · stopped 用户停止 · error */
function createPart(extra = {}) {
  return { text: '', status: 'idle', ...extra }
}

export function createSessionState() {
  return {
    id: 0,
    kind: '',
    text: '',
    mode: 'learn',
    sourceLang: 'auto',
    targetLang: 'zh-CN',
    explainLang: 'zh-CN',
    modelId: '',
    translation: createPart(),
    explanation: createPart(),
    /** 追问：[{ question, text, status }] */
    turns: [],
    /** { stage, code, message } */
    error: null,
    /** 正在跑的阶段：translate | explain | chat */
    busy: ''
  }
}

/** 有内容可作为上下文（完成、被停止或中途出错但已有文字）。 */
function hasText(part) {
  return Boolean(part.text.trim())
}

export function canAsk(state) {
  return state.kind === 'text' && !state.busy && hasText(state.translation)
}

/** 请求体：只带本次选中的文字、用户的追问和本轮对话，不带别的。 */
export function buildRequest(state, stage, question = '') {
  const body = {
    stage,
    text: state.text,
    source_lang: state.sourceLang,
    target_lang: state.targetLang,
    explain_lang: state.explainLang,
    model_id: state.modelId || null
  }
  if (stage === 'translate') return body
  body.translation = state.translation.text
  if (stage === 'explain') return body
  body.explanation = state.mode === 'learn' ? state.explanation.text : ''
  body.history = state.turns
    .filter((turn) => turn.status !== 'streaming' && turn.status !== 'error' && hasText(turn))
    .map((turn) => ({ question: turn.question, answer: turn.text }))
  body.question = question
  return body
}

/**
 * @param {ReturnType<typeof createSessionState>} state
 * @param {{ stream: (body: object, options: { signal: AbortSignal, onEvent: (event: object) => void }) => Promise<unknown> }} deps
 */
export function createTranslateController(state, { stream }) {
  let run = 0
  let abort = null

  /** 中止正在跑的请求；已经出来的内容留着。 */
  function cancel() {
    run += 1
    abort?.abort()
    abort = null
    state.busy = ''
    for (const part of [state.translation, state.explanation, ...state.turns]) {
      if (part.status === 'streaming') part.status = hasText(part) ? 'stopped' : 'idle'
    }
  }

  async function runStage(stage, part, body) {
    cancel()
    const token = run
    const controller = new AbortController()
    abort = controller
    state.error = null
    state.busy = stage
    part.text = ''
    part.status = 'streaming'

    let finished = false
    let failure = null
    try {
      await stream(body, {
        signal: controller.signal,
        onEvent(event) {
          if (token !== run) return
          if (event.type === 'delta') part.text += event.text
          else if (event.type === 'done') finished = true
          else if (event.type === 'error') failure = { code: event.code || '', message: event.error || '翻译失败' }
        }
      })
      if (!finished && !failure) failure = { code: '', message: '连接中断，内容不完整' }
    } catch (error) {
      failure = { code: '', message: error?.message || String(error) }
    }
    if (token !== run) return false

    abort = null
    state.busy = ''
    part.status = failure ? 'error' : 'done'
    state.error = failure ? { stage, ...failure } : null
    return !failure
  }

  async function translate() {
    cancel()
    state.explanation = createPart()
    state.turns = []
    const ok = await runStage('translate', state.translation, buildRequest(state, 'translate'))
    if (ok && state.mode === 'learn') await explain()
  }

  async function explain() {
    await runStage('explain', state.explanation, buildRequest(state, 'explain'))
  }

  return {
    /** 打开一段新的选区：上一段的内容与对话全部清空。payload 来自桌面端。 */
    async open(payload) {
      cancel()
      Object.assign(state, createSessionState(), {
        id: payload.id,
        kind: payload.kind,
        text: payload.text || '',
        mode: payload.mode === 'quick' ? 'quick' : 'learn',
        sourceLang: payload.source_lang || 'auto',
        targetLang: payload.target_lang || 'zh-CN',
        explainLang: payload.explain_lang || 'zh-CN',
        modelId: payload.model_id || ''
      })
      if (state.kind === 'text') await translate()
    },

    /** 用当前原文重新翻译，可以顺带换目标语言或模型（只影响这个窗口）。 */
    async retranslate(changes = {}) {
      if (state.kind !== 'text') return
      Object.assign(state, changes)
      await translate()
    },

    /** 切换模式：译文不重跑，只补上或收起解读。 */
    async setMode(mode) {
      if (state.mode === mode) return
      state.mode = mode
      if (mode === 'quick') {
        if (state.busy === 'explain') cancel()
        if (state.error?.stage === 'explain') state.error = null
        if (state.explanation.status !== 'done') state.explanation = createPart()
      } else if (!state.busy && state.translation.status === 'done' && state.explanation.status !== 'done') {
        await explain()
      }
    },

    async ask(question) {
      const asked = String(question || '').trim()
      if (!asked || !canAsk(state)) return false
      const body = buildRequest(state, 'chat', asked)
      state.turns.push(createPart({ question: asked }))
      await runStage('chat', state.turns[state.turns.length - 1], body)
      return true
    },

    stop: cancel,

    /** 重跑出错的那一步。 */
    async retry() {
      const stage = state.error?.stage
      if (stage === 'translate') return translate()
      if (stage === 'explain') return explain()
      if (stage === 'chat') {
        const turn = state.turns[state.turns.length - 1]
        const question = turn.question
        turn.status = 'error'
        return void (await runStage('chat', turn, buildRequest(state, 'chat', question)))
      }
    },

    /** 关窗：中止请求并清空全部内容。 */
    reset() {
      cancel()
      Object.assign(state, createSessionState())
    }
  }
}

/** 原文是单词、短语、术语：按词条排版（大字、音标与词性分行）。 */
export function isTerm(text) {
  const value = String(text || '').trim()
  return value.length > 0 && value.length <= TERM_CHARS && !value.includes('\n') &&
    !/[.!?。！？;；:：]$/.test(value) && value.split(/\s+/).length <= TERM_WORDS
}

/** 长段落的原文默认折叠。 */
export function shouldCollapse(text) {
  const value = String(text || '')
  return value.length > COLLAPSE_CHARS || value.split('\n').length > COLLAPSE_LINES
}

const PART_OF_SPEECH = /^((?:n|v|vt|vi|adj|adv|prep|conj|pron|int|num|art|aux|abbr|phr)\.(?:\s*[/&]\s*(?:n|v|vt|vi|adj|adv)\.)*)\s*(.+)$/i

/** 词条译文逐行分类：音标行、「词性 + 释义」行、普通行。 */
export function termLines(text) {
  return String(text || '').split('\n').map((line) => line.trim()).filter(Boolean).map((line) => {
    const entry = PART_OF_SPEECH.exec(line)
    if (entry) return { type: 'entry', pos: entry[1], text: entry[2] }
    const phonetic = line.length <= 80 && /(^|\s|　)[/[][^/\]]+[/\]]/.test(line)
    return { type: phonetic ? 'phonetic' : 'plain', text: line }
  })
}

/**
 * 输入框里的按键：Enter 发送、Shift+Enter 换行；输入法组字时的 Enter / Esc 归输入法。
 * @returns {'send' | 'close' | null}
 */
export function inputKeyIntent(event) {
  if (event.isComposing || event.keyCode === 229) return null
  if (event.key === 'Enter' && !event.shiftKey) return 'send'
  if (event.key === 'Escape') return 'close'
  return null
}

/** 出错时底栏给的动作：没配模型去设置，其余重试。 */
export function errorAction(error) {
  if (!error) return null
  if (error.code === 'no_model') return { type: 'settings', label: '去配置' }
  if (error.code === 'model_not_found' && /已被删除/.test(error.message)) return null
  return { type: 'retry', label: '重试' }
}
