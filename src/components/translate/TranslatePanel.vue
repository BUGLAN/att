<template>
  <!--
    翻译悬浮窗：原文 → 译文 → 解读 → 追问，自上而下一条阅读线，每段左侧用一个旁注字标明。
    窗口尺寸只随拖动变化，内容在中间滚动；错误放在底栏。窗口平时不接收键盘焦点，点输入框或选字时才去要。
  -->
  <section ref="root" class="panel" :class="{ 'is-dragging': dragging }" role="dialog" aria-label="划词翻译" @keydown="handleKeydown">
    <span
      v-for="handle in RESIZE_HANDLES"
      :key="handle.name"
      class="panel-resize"
      :class="`panel-resize-${handle.name}`"
      aria-hidden="true"
      @pointerdown="startDrag($event, handle.edges)"
    ></span>

    <header class="panel-head" @pointerdown="startMove">
      <span class="ui-seal panel-seal" aria-hidden="true"><span class="ui-seal-ink">{{ T.brand }}</span></span>
      <PanelMenu
        ref="languageMenu"
        class="panel-language"
        title="目标语言"
        :items="LANGUAGE_ITEMS"
        :value="state.targetLang"
        :disabled="state.kind !== 'text'"
        @select="(targetLang) => controller.retranslate({ targetLang })"
      >
        <span class="panel-direction">
          <span>{{ languageLabel(state.sourceLang) }}</span>
          <i aria-hidden="true">→</i>
          <b>{{ languageLabel(state.targetLang) }}</b>
        </span>
      </PanelMenu>
      <span class="panel-grip"></span>
      <div class="panel-modes" role="radiogroup" aria-label="模式">
        <button
          v-for="mode in MODES"
          :key="mode.value"
          type="button"
          role="radio"
          :data-tip="mode.label"
          :aria-checked="state.mode === mode.value"
          :class="{ 'is-on': state.mode === mode.value }"
          @click="controller.setMode(mode.value)"
        >{{ mode.short }}</button>
      </div>
      <button
        type="button"
        class="ui-gbtn"
        :class="{ 'is-on': pinned }"
        :data-tip="pinned ? '取消固定' : '固定窗口'"
        :aria-label="pinned ? '取消固定' : '固定窗口'"
        :aria-pressed="pinned"
        @click="togglePin"
      >{{ T.pin }}</button>
      <button type="button" class="ui-gbtn" data-tip="关闭" aria-label="关闭" @click="translatePanel.close()">{{ G.close }}</button>
      <span v-if="state.busy" class="ui-flow" aria-hidden="true"></span>
    </header>

    <div v-if="state.kind === 'permission'" class="panel-problem">
      <span class="ui-glyph-tile ui-glyph-tile--lg">{{ T.permission }}</span>
      <p>读取选中文字需要「辅助功能」权限。<br>授权后请重启落墨。</p>
      <button type="button" class="ui-tbtn is-line is-gold" @click="openPermission">打开系统设置</button>
    </div>

    <div v-else ref="scroller" class="panel-body" @pointerup="handleBodyPointerUp">
      <PanelNote kind="source" :glyph="T.source" label="原文" :copy-text="state.text">
        <p class="source" :class="{ 'is-term': term, 'is-folded': collapsible && !expanded }">{{ state.text }}</p>
        <button v-if="collapsible" type="button" class="fold" @click="expanded = !expanded">{{ expanded ? '收起' : '展开全文' }}</button>
      </PanelNote>

      <PanelNote
        kind="translation"
        :glyph="T.translation"
        label="译文"
        :copy-text="state.translation.text"
        :busy="state.busy === 'translate'"
      >
        <p v-if="!state.translation.text" class="waiting">{{ waitingText(state.translation, '正在翻译…') }}</p>
        <div v-else-if="term" class="entry">
          <p v-for="(line, i) in entryLines" :key="i" :class="`entry-${line.type}`"><i v-if="line.pos">{{ line.pos }}</i>{{ line.text }}</p>
        </div>
        <p v-else class="translation"><PlainText :source="state.translation.text" /><span v-if="state.busy === 'translate'" class="typing-cursor"></span></p>
      </PanelNote>

      <PanelNote
        v-if="showExplanation"
        kind="explanation"
        :glyph="T.explanation"
        label="解读"
        :copy-text="state.explanation.text"
        :busy="state.busy === 'explain'"
      >
        <p v-if="!state.explanation.text" class="waiting">{{ waitingText(state.explanation, '正在解读…') }}</p>
        <MarkdownView v-else :source="state.explanation.text" />
      </PanelNote>

      <template v-for="(turn, i) in state.turns" :key="i">
        <PanelNote kind="question" :glyph="T.question" label="追问">
          <p class="question">{{ turn.question }}</p>
        </PanelNote>
        <PanelNote kind="answer" :glyph="T.answer" label="回答" :copy-text="turn.text" :busy="turn.status === 'streaming'">
          <p v-if="!turn.text" class="waiting">{{ waitingText(turn, '正在回答…') }}</p>
          <MarkdownView v-else :source="turn.text" />
        </PanelNote>
      </template>
    </div>

    <footer v-if="state.kind !== 'permission'" class="panel-foot">
      <div v-if="state.error" class="panel-error" role="alert">
        <span class="ui-dot err"></span>
        <p>{{ state.error.message }}</p>
        <button v-if="action" type="button" class="ui-tbtn is-gold" @click="runErrorAction">{{ action.label }}</button>
      </div>
      <div class="ask" :class="{ 'is-focused': inputFocused }">
        <textarea
          ref="input"
          v-model="draft"
          rows="1"
          placeholder="接着追问"
          aria-label="追问"
          spellcheck="false"
          @pointerdown="translatePanel.focus()"
          @focus="inputFocused = true"
          @blur="inputFocused = false"
          @input="fitInput"
          @keydown="handleInputKeydown"
        ></textarea>
        <button
          v-if="state.busy"
          type="button"
          class="ui-gbtn ask-button"
          data-tip="停止生成"
          aria-label="停止生成"
          @click="controller.stop()"
        >{{ T.stop }}</button>
        <button
          v-else
          type="button"
          class="ui-gbtn ask-button is-send"
          data-tip="发送（Enter）"
          aria-label="发送追问"
          :disabled="!draft.trim() || !canAsk(state)"
          @click="send"
        >{{ T.send }}</button>
      </div>
      <div class="panel-meta">
        <PanelMenu
          ref="modelMenu"
          class="panel-model"
          title="翻译模型"
          placement="top"
          :items="modelItems"
          :value="currentModel?.id || ''"
          @select="(modelId) => controller.retranslate({ modelId })"
        ><span class="panel-model-name">{{ modelName }}</span></PanelMenu>
        <button type="button" class="ui-tbtn panel-redo" @click="controller.retranslate()">
          <span class="ui-tbtn-glyph">{{ G.refresh }}</span>重新翻译
        </button>
      </div>
    </footer>

    <span v-if="tip.text" class="tip" :class="{ 'is-above': tip.above }" :style="{ left: `${tip.x}px`, top: `${tip.y}px` }" aria-hidden="true">{{ tip.text }}</span>
  </section>
</template>

<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api } from '@/api/client'
import { useElectron } from '@/composables/useElectron'
import { ACTION_GLYPHS as G, TRANSLATE_GLYPHS as T } from '@/components/common/glyphs.mjs'
import MarkdownView, { PlainText } from './MarkdownView.js'
import PanelMenu from './PanelMenu.vue'
import PanelNote from './PanelNote.vue'
import { LANGUAGES, MODES, languageLabel } from './languages.mjs'
import { effectiveModel, modelLabel } from './modelDestination.mjs'
import {
  canAsk,
  createSessionState,
  createTranslateController,
  errorAction,
  inputKeyIntent,
  isTerm,
  shouldCollapse,
  termLines
} from './translateSession.mjs'

const RESIZE_HANDLES = [
  { name: 'top', edges: { top: true } },
  { name: 'bottom', edges: { bottom: true } },
  { name: 'left', edges: { left: true } },
  { name: 'right', edges: { right: true } },
  { name: 'top-left', edges: { top: true, left: true } },
  { name: 'top-right', edges: { top: true, right: true } },
  { name: 'bottom-left', edges: { bottom: true, left: true } },
  { name: 'bottom-right', edges: { bottom: true, right: true } }
]
const LANGUAGE_ITEMS = LANGUAGES.map(({ code, label }) => ({ value: code, label }))
/** 输入框最多长到几行，再多就在框内滚动（窗口尺寸不变） */
const INPUT_MAX_HEIGHT = 84
/** 离底部这么近时，新内容出来跟着往下滚 */
const STICK_DISTANCE = 40

/** 指着按钮这么久才出提示 */
const TIP_DELAY_MS = 350

const { translatePanel, openPermissionSettings, openMainSettings } = useElectron()

const state = reactive(createSessionState())
const controller = createTranslateController(state, { stream: api.translateStream })
const pinned = ref(false)
const expanded = ref(false)
const draft = ref('')
const inputFocused = ref(false)
const dragging = ref(false)
const llm = ref({ models: [], profiles: [], default_model_id: '', loaded: false })
const root = ref(null)
const tip = reactive({ text: '', x: 0, y: 0, above: false })
const scroller = ref(null)
const input = ref(null)
const languageMenu = ref(null)
const modelMenu = ref(null)

const term = computed(() => isTerm(state.text))
const entryLines = computed(() => termLines(state.translation.text))
const collapsible = computed(() => shouldCollapse(state.text))
const showExplanation = computed(() => state.mode === 'learn' && state.explanation.status !== 'idle')
const action = computed(() => errorAction(state.error))
const currentModel = computed(() => effectiveModel(llm.value.models, state.modelId, llm.value.default_model_id))
const modelName = computed(() => {
  if (currentModel.value) return modelLabel(currentModel.value)
  if (!llm.value.loaded) return ''
  return llm.value.models.length ? '选择模型' : '未配置模型'
})
const modelItems = computed(() => llm.value.models.map((model) => ({
  value: model.id,
  label: modelLabel(model),
  hint: llm.value.profiles.find((profile) => profile.id === model.profile_id)?.name || ''
})))

function waitingText(part, busyText) {
  if (part.status === 'streaming') return busyText
  if (part.status === 'error') return '没有完成'
  return part.status === 'idle' || part.status === 'stopped' ? '已停止' : ''
}

async function loadModels() {
  try {
    const result = await api.getLLMState()
    llm.value = { models: result.models || [], profiles: result.profiles || [], default_model_id: result.default_model_id || '', loaded: true }
  } catch (error) {
    console.error('[Translate] 读取模型列表失败:', error?.message || error)
    llm.value = { ...llm.value, loaded: true }
  }
}

function openSession(session) {
  if (!session || session.id <= state.id) return
  pinned.value = session.pinned === true
  expanded.value = false
  draft.value = ''
  void nextTick(() => {
    fitInput()
    if (scroller.value) scroller.value.scrollTop = 0
  })
  void loadModels()
  void controller.open(session)
}

function closeSession() {
  setHovered(null)
  const last = state.id
  controller.reset()
  // 序号留着：关窗前发出的旧推送晚到时不能再打开
  state.id = last
  pinned.value = false
  draft.value = ''
  languageMenu.value?.close()
  modelMenu.value?.close()
}

async function togglePin() {
  pinned.value = !pinned.value
  await translatePanel.pin(pinned.value)
}

async function send() {
  const question = draft.value
  if (!question.trim() || !canAsk(state)) return
  draft.value = ''
  void nextTick(() => {
    fitInput()
    scrollToEnd()
  })
  await controller.ask(question)
}

function handleInputKeydown(event) {
  if (inputKeyIntent(event) === 'send') {
    event.preventDefault()
    void send()
  }
}

function handleKeydown(event) {
  if (inputKeyIntent(event) !== 'close') return
  event.preventDefault()
  // Esc 先收菜单，再收窗口
  const closed = [languageMenu.value?.close(), modelMenu.value?.close()]
  if (!closed.some(Boolean)) void translatePanel.close()
}

function fitInput() {
  const el = input.value
  if (!el) return
  el.style.height = 'auto'
  el.style.height = `${Math.min(el.scrollHeight, INPUT_MAX_HEIGHT)}px`
}

function scrollToEnd() {
  const el = scroller.value
  if (el) el.scrollTop = el.scrollHeight
}

// 在译文里选了字：要到焦点，⌘C / Ctrl+C 才会发到这里
function handleBodyPointerUp() {
  const selection = window.getSelection()
  if (selection && !selection.isCollapsed) void translatePanel.focus()
}

function runErrorAction() {
  if (action.value?.type === 'settings') void openMainSettings('llm')
  else void controller.retry()
}

async function openPermission() {
  await openPermissionSettings('accessibility')
  await translatePanel.close()
}

function startMove(event) {
  if (event.target.closest('button, .menu')) return
  startDrag(event, null)
}

// 位移由桌面端按系统光标计算：窗口自己在动，页面坐标不可靠
function startDrag(event, edges) {
  if (event.button !== 0) return
  event.preventDefault()
  const target = event.currentTarget
  target.setPointerCapture(event.pointerId)
  dragging.value = true
  void translatePanel.dragStart(edges)
  let frame = 0
  const onMove = () => {
    if (frame) return
    frame = requestAnimationFrame(() => {
      frame = 0
      void translatePanel.drag(false)
    })
  }
  const onUp = () => {
    cancelAnimationFrame(frame)
    target.removeEventListener('pointermove', onMove)
    target.removeEventListener('pointerup', onUp)
    target.removeEventListener('pointercancel', onUp)
    dragging.value = false
    void translatePanel.drag(true)
  }
  target.addEventListener('pointermove', onMove)
  target.addEventListener('pointerup', onUp)
  target.addEventListener('pointercancel', onUp)
}

// 悬停由桌面端报来的光标位置决定（见 translate/panel.rs 的 track_pointer），样式统一写 [data-hover]
let hovered = null
let tipTimer = 0
function setHovered(point) {
  const under = point && !dragging.value ? document.elementFromPoint(point[0], point[1]) : null
  const next = under?.closest('button:not(:disabled)') || null
  if (next === hovered) return
  hovered?.removeAttribute('data-hover')
  next?.setAttribute('data-hover', '')
  hovered = next
  clearTimeout(tipTimer)
  tip.text = ''
  if (next?.dataset.tip) tipTimer = setTimeout(() => showTip(next), TIP_DELAY_MS)
}

function showTip(target) {
  const box = target.getBoundingClientRect()
  const panel = root.value.getBoundingClientRect()
  tip.above = box.top - panel.top > panel.height / 2
  tip.x = Math.min(box.left + box.width / 2 - panel.left, panel.width - 44)
  tip.y = tip.above ? box.top - panel.top - 6 : box.bottom - panel.top + 6
  tip.text = target.dataset.tip
}

// 追问的回答边出边跟着滚；用户往上翻看时不打扰。译文和解读从头读起，不自动滚
watch(() => state.turns[state.turns.length - 1]?.text, () => {
  const el = scroller.value
  if (!el || el.scrollHeight - el.scrollTop - el.clientHeight > STICK_DISTANCE) return
  void nextTick(scrollToEnd)
})

onMounted(async () => {
  translatePanel.onPointer(setHovered)
  translatePanel.onOpen(openSession)
  translatePanel.onClose(closeSession)
  // 窗口第一次创建时页面加载晚于推送：补拉当前会话（按序号去重）
  openSession(await translatePanel.getSession())
})

onBeforeUnmount(() => {
  clearTimeout(tipTimer)
  controller.reset()
})
</script>

<style scoped>
.panel {
  position: relative;
  display: flex;
  flex-direction: column;
  width: 100%;
  height: 100%;
  overflow: hidden;
  border: 1px solid var(--line-soft-strong);
  border-radius: var(--r-md);
  /* 不透明：浮在密集的文字上面，透一点底都会干扰阅读 */
  background: var(--bg-card);
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.42), var(--edge-hi);
}

/* ---------- 边缘拖动 ---------- */
.panel-resize { position: absolute; z-index: 20; }
.panel-resize-top { top: 0; left: 12px; right: 12px; height: 5px; cursor: ns-resize; }
.panel-resize-bottom { bottom: 0; left: 12px; right: 12px; height: 5px; cursor: ns-resize; }
.panel-resize-left { top: 12px; bottom: 12px; left: 0; width: 5px; cursor: ew-resize; }
.panel-resize-right { top: 12px; bottom: 12px; right: 0; width: 5px; cursor: ew-resize; }
.panel-resize-top-left { top: 0; left: 0; width: 12px; height: 12px; cursor: nwse-resize; }
.panel-resize-bottom-right { bottom: 0; right: 0; width: 12px; height: 12px; cursor: nwse-resize; }
.panel-resize-top-right { top: 0; right: 0; width: 12px; height: 12px; cursor: nesw-resize; }
.panel-resize-bottom-left { bottom: 0; left: 0; width: 12px; height: 12px; cursor: nesw-resize; }

/* ---------- 头部 ---------- */
.panel-head {
  position: relative;
  z-index: 3;
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
  height: 42px;
  padding: 0 10px 0 12px;
  border-bottom: 1px solid var(--line-soft);
  cursor: grab;
}

.panel.is-dragging .panel-head { cursor: grabbing; }
.panel-seal { width: 22px; height: 22px; margin-right: 2px; font-size: 13px; }
.panel-language { flex: 0 1 auto; }
.panel-direction { display: inline-flex; gap: 5px; min-width: 0; overflow: hidden; }
.panel-direction i { font-style: normal; color: var(--text-3); }
.panel-direction b { font-weight: 500; color: var(--text-1); }
.panel-grip { flex: 1; align-self: stretch; }

.panel-modes {
  display: flex;
  flex: none;
  margin-right: 4px;
  padding: 2px;
  border-radius: var(--r-sm);
  background: var(--white-tint);
}

.panel-modes button {
  height: 22px;
  padding: 0 8px;
  border: 0;
  border-radius: 4px;
  background: transparent;
  color: var(--text-2);
  font: inherit;
  font-size: var(--fs-cap);
  cursor: pointer;
  transition: background-color var(--t-fast) var(--ease), color var(--t-fast) var(--ease);
}

.panel-modes button[data-hover] { color: var(--text-1); }
.panel-modes button.is-on { background: var(--bg-hover); color: var(--text-1); }
.panel-modes button:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.panel-head .ui-gbtn { width: 26px; height: 26px; }
/* 固定中：悬停时也保持金色，看得出是开着的 */
.panel-head .ui-gbtn.is-on { background: var(--accent-dim); color: var(--accent-hi); }

/* ---------- 正文 ---------- */
.panel-body {
  flex: 1;
  min-height: 0;
  padding: 4px 8px 8px 14px;
  overflow-y: auto;
  overscroll-behavior: contain;
  scrollbar-width: thin;
  scrollbar-color: var(--scroll-thumb) transparent;
}

.panel-body p { margin: 0; }

.panel-body :deep(.note-translation),
.panel-body :deep(.note-explanation),
.panel-body :deep(.note-question) { border-top: 1px solid var(--line-soft); }
.panel-body :deep(.note-question) { padding-bottom: 2px; }

.source {
  color: var(--text-2);
  font-size: var(--fs-sm);
  line-height: 1.65;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

/* 单词、短语、术语：像词典里的词头 */
.source.is-term {
  color: var(--text-1);
  font-family: 'Iowan Old Style', Georgia, 'Songti SC', 'Noto Serif SC', serif;
  font-size: 21px;
  font-weight: 600;
  line-height: 1.3;
}

.source.is-folded {
  display: -webkit-box;
  overflow: hidden;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
}

.fold {
  margin-top: 2px;
  padding: 2px 0;
  border: 0;
  background: none;
  color: var(--text-3);
  font: inherit;
  font-size: var(--fs-cap);
  cursor: pointer;
}

.fold[data-hover] { color: var(--accent); }
.fold:focus-visible { outline: none; color: var(--accent); }

.translation {
  color: var(--text-1);
  font-size: var(--fs-md);
  line-height: 1.75;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

.waiting { padding-top: 2px; color: var(--text-3); font-size: var(--fs-sm); line-height: 1.6; }
.question { color: var(--text-1); font-size: var(--fs-base); line-height: 1.65; white-space: pre-wrap; overflow-wrap: anywhere; }

.entry { display: grid; gap: 4px; color: var(--text-1); font-size: var(--fs-md); line-height: 1.6; overflow-wrap: anywhere; }
.entry-phonetic { color: var(--text-2); font-size: var(--fs-sm); }
.entry-entry i { margin-right: 8px; color: var(--accent); font-family: Georgia, serif; font-size: var(--fs-base); }

/* ---------- Markdown（解读与回答） ---------- */
.panel-body :deep(.md) { color: var(--text-1); font-size: var(--fs-base); line-height: 1.72; overflow-wrap: anywhere; }
.panel-body :deep(.md > * + *) { margin-top: 8px; }
.panel-body :deep(.md-heading) { margin: 0; color: var(--accent-hi); font-size: var(--fs-sm); font-weight: 600; line-height: 1.7; }
.panel-body :deep(.md > * + .md-heading) { margin-top: 14px; }
.panel-body :deep(.md-heading + *) { margin-top: 2px; }
.panel-body :deep(.md ul),
.panel-body :deep(.md ol) { padding-left: 18px; }
.panel-body :deep(.md ul), .panel-body :deep(.md ol), .panel-body :deep(.md blockquote) { margin-bottom: 0; }
.panel-body :deep(.md li + li) { margin-top: 4px; }
.panel-body :deep(.md li::marker) { color: var(--text-3); }
.panel-body :deep(.md li > ul), .panel-body :deep(.md li > ol) { margin: 4px 0 0; }
.panel-body :deep(.md blockquote) { margin-left: 0; margin-right: 0; padding-left: 10px; border-left: 2px solid var(--line-strong); color: var(--text-2); }
.panel-body :deep(.md hr) { height: 1px; border: 0; background: var(--line-soft); }
.panel-body :deep(code) { padding: 1px 4px; border-radius: 4px; background: var(--white-tint); font-family: var(--font-mono); font-size: 0.9em; }
.panel-body :deep(.md-code) { margin-bottom: 0; padding: 8px 10px; overflow-x: auto; border: 1px solid var(--line-soft); border-radius: var(--r-sm); background: var(--scrim-veil); line-height: 1.55; }
.panel-body :deep(.md-code code) { padding: 0; background: none; font-size: var(--fs-cap); overflow-wrap: normal; }
.panel-body :deep(.md-link) { color: var(--info); }
.panel-body :deep(.md-table) { overflow-x: auto; }
.panel-body :deep(table) { border-collapse: collapse; font-size: var(--fs-sm); }
.panel-body :deep(th), .panel-body :deep(td) { padding: 4px 8px; border: 1px solid var(--line-soft-strong); text-align: left; vertical-align: top; }

/* ---------- 底栏 ---------- */
.panel-foot { position: relative; z-index: 2; flex: none; padding: 8px 12px 6px; border-top: 1px solid var(--line-soft); }

.panel-error { display: flex; align-items: flex-start; gap: 8px; margin-bottom: 8px; color: var(--err); font-size: var(--fs-cap); line-height: 18px; }
.panel-error .ui-dot { margin-top: 6px; }
.panel-error p { flex: 1; min-width: 0; max-height: 72px; margin: 0; overflow-y: auto; overflow-wrap: anywhere; user-select: text; cursor: text; }
.panel-error .ui-tbtn { flex: none; height: 24px; margin-top: -3px; padding: 0 8px; font-size: var(--fs-cap); }

.ask {
  display: flex;
  align-items: flex-end;
  gap: 4px;
  padding: 3px 4px 3px 10px;
  border: 1px solid var(--line-soft-strong);
  border-radius: var(--r-sm);
  background: var(--white-veil);
  transition: border-color var(--t-fast) var(--ease);
}

.ask.is-focused { border-color: var(--accent-line-strong); }

.ask textarea {
  flex: 1;
  min-width: 0;
  height: 28px;
  padding: 4px 0;
  border: 0;
  outline: 0;
  resize: none;
  background: none;
  color: var(--text-1);
  font: inherit;
  font-size: var(--fs-sm);
  line-height: 20px;
  user-select: text;
  scrollbar-width: thin;
}

.ask textarea::placeholder { color: var(--text-3); }
.ask-button { width: 28px; height: 28px; }

.panel-meta { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 4px; }
.panel-model { margin-left: -6px; }
.panel-model-name { min-height: 16px; overflow: hidden; text-overflow: ellipsis; }
.panel-redo { flex: none; height: 26px; margin-right: -6px; padding: 0 6px; font-size: var(--fs-cap); }

/* ---------- 悬停与提示 ----------
   窗口平时不是活动窗口，:hover 点过之后会卡住：先把共用按钮的 :hover 抹平，再按 [data-hover] 上色 */
.panel :deep(.ui-gbtn:not([data-hover], .is-on)) { background: transparent; color: var(--text-3); }
.panel :deep(.ui-gbtn[data-hover]:not(.is-on)) { background: var(--bg-hover); color: var(--text-1); }
.panel :deep(.ui-tbtn:not([data-hover])) { background: transparent; }
.panel :deep(.ui-tbtn:not([data-hover], .is-gold)) { color: var(--text-2); }
.panel :deep(.ui-tbtn:not([data-hover], .is-gold) .ui-tbtn-glyph) { color: var(--text-3); }
.panel :deep(.ui-tbtn[data-hover]) { background: var(--bg-hover); }
.panel .ask-button.is-send:not(:disabled) { color: var(--accent); }

.tip {
  position: absolute;
  z-index: 30;
  padding: 3px 8px;
  border: 1px solid var(--line-strong);
  border-radius: var(--r-sm);
  background: var(--bg-raise);
  color: var(--text-1);
  font-size: var(--fs-cap);
  line-height: 18px;
  white-space: nowrap;
  pointer-events: none;
  transform: translateX(-50%);
}

.tip.is-above { transform: translate(-50%, -100%); }

/* ---------- 缺权限 ---------- */
.panel-problem { flex: 1; display: grid; place-content: center; justify-items: center; gap: 14px; padding: 16px; color: var(--text-2); font-size: var(--fs-sm); line-height: 1.8; text-align: center; }
.panel-problem p { margin: 0; }
</style>
