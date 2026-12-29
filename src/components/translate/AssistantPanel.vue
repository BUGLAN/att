<template>
  <div ref="scroller" class="panel-body" @pointerup="focusSelection">
    <PanelNote v-if="state.text" kind="source" :glyph="T.source" label="原文" :copy-text="state.text">
      <p class="source" :class="{ 'is-folded': !expanded && shouldCollapse(state.text) }">{{ state.text }}</p>
      <button v-if="shouldCollapse(state.text)" type="button" class="fold" @click="expanded = !expanded">
        {{ expanded ? '收起' : '展开全文' }}
      </button>
    </PanelNote>

    <div v-for="(item, i) in state.materials" :key="i" class="material">
      <button type="button" class="ui-tbtn" :aria-expanded="preview === item" @click="preview = preview === item ? null : item">
        <span class="ui-tbtn-glyph">{{ preview === item ? '−' : '+' }}</span>
        <span class="ellipsis">{{ item.label }}</span>
        <small>{{ textLength(item.text) }} 字</small>
      </button>
      <button type="button" class="ui-gbtn" data-tip="移除材料" :aria-label="'移除' + item.label" :disabled="locked" @click="remove(i)">刪</button>
      <p v-if="preview === item" class="source">{{ item.text }}</p>
    </div>

    <div v-if="!state.turns.length" class="welcome" :class="{ 'has-source': hasSource }">
      <h3>{{ hasSource && suggestions.length ? '用什么技能处理？' : '想让落墨做什么？' }}</h3>
      <div class="suggestions">
        <button v-for="item in suggestions" :key="item.id" type="button" class="ui-tbtn is-line"
          :data-tip="item.description" :disabled="locked" @click="choose(item)">{{ item.name }}</button>
      </div>
    </div>

    <template v-for="(turn, i) in state.turns" :key="i">
      <PanelNote kind="question" :glyph="T.question" label="指令">
        <p class="question">{{ turn.question }}</p>
      </PanelNote>
      <PanelNote kind="answer" :glyph="T.answer" label="回答" :busy="turn.status === 'streaming'"
        :copy-text="turn.status === 'done' ? turn.text : ''">
        <p v-if="turn.sources.length" class="used-sources">已读取 {{ turn.sources.join('、') }}</p>
        <MarkdownView v-if="turn.text" :source="turn.text" />
        <p v-if="turn.status === 'stopped'" class="waiting">已停止</p>
        <p v-else-if="turn.status === 'error'" class="waiting">未完成</p>
        <p v-else-if="!turn.text" class="waiting">{{ state.busy }}</p>
      </PanelNote>
    </template>

    <div v-if="last && !state.busy" class="actions">
      <button v-if="previous" type="button" class="ui-tbtn" :disabled="locked" @click="retry">重新生成</button>
      <template v-if="last.status === 'done'">
        <button type="button" class="ui-tbtn" :disabled="locked" @click="controller.write('copy')">复制</button>
        <button v-if="state.canReplace" type="button" class="ui-tbtn is-gold" :disabled="locked" @click="controller.write('replace')">替换原文</button>
        <button v-if="state.canInsert" type="button" class="ui-tbtn is-gold" :disabled="locked" @click="controller.write('insert')">插入原处</button>
      </template>
    </div>
  </div>

  <footer class="panel-foot assistant-foot">
    <div v-if="state.error" class="panel-error" role="alert">
      <span class="ui-dot err"></span>
      <p>{{ state.error.message }}</p>
      <button v-if="state.error.code === 'no_model'" type="button" class="ui-tbtn is-gold" @click="openMainSettings('llm')">去配置</button>
      <button v-else-if="last?.status === 'error'" type="button" class="ui-tbtn is-gold" :disabled="locked" @click="retry">重试</button>
      <button type="button" class="ui-gbtn" aria-label="关闭提示" @click="state.error = null">關</button>
    </div>
    <div class="tools">
      <PanelMenu ref="skillMenu" title="选择技能" placement="top" :items="skillItems" :value="skill?.id" :disabled="locked" @select="selectSkill">
        <span class="ellipsis">{{ skill?.name || (last ? '继续追问' : '选择技能') }}</span>
      </PanelMenu>
      <button type="button" class="ui-tbtn" :disabled="locked" @click="openPicker">＋ 材料</button>
      <button type="button" class="ui-tbtn dispatch" :class="{ 'is-gold': agent }" :aria-pressed="agent"
        :disabled="locked" data-tip="允许模型按需调用技能" @click="toggleAgent">智能调度</button>
      <PanelMenu ref="outputMenu" title="完成后" placement="top" end :items="outputs" :value="output" :disabled="!canAutoOutput || locked" @select="output = $event">
        {{ canAutoOutput ? outputName : '仅预览' }}
      </PanelMenu>
    </div>
    <div class="ask" :class="{ 'is-focused': focused }">
      <textarea ref="input" v-model="draft" rows="1" :readonly="reading" :placeholder="placeholder" aria-label="指令" spellcheck="false"
        @pointerdown="translatePanel.focus()" @focus="focused = true" @blur="focused = false"
        @keydown="handleInput" />
      <button type="button" class="ui-gbtn ask-button" :class="{ 'is-on': listening }"
        :data-tip="voiceLabel" :aria-label="voiceLabel" :disabled="locked && !listening" @click="toggleVoice">{{ listening ? '停' : '錄' }}</button>
      <button v-if="last?.status === 'streaming'" type="button" class="ui-gbtn ask-button" data-tip="停止生成"
        aria-label="停止生成" @click="controller.stop">{{ T.stop }}</button>
      <button v-else type="button" class="ui-gbtn ask-button is-send" data-tip="发送（Enter）"
        aria-label="发送" :disabled="!canSend" @click="send">{{ T.send }}</button>
    </div>
    <div class="panel-meta">
      <PanelMenu ref="modelMenu" class="panel-model" title="助手模型" placement="top" :items="modelItems"
        :value="model?.id" :disabled="locked" @select="modelId = $event">
        <span class="panel-model-name">{{ modelName }}</span>
      </PanelMenu>
      <span role="status" class="status ellipsis">{{ status }}</span>
    </div>
  </footer>

  <MaterialPicker v-if="picker" :materials="state.materials" :settings="config.settings"
    @add="state.materials.push($event)" @close="picker = false" />
</template>

<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue'
import { api } from '@/api/client'
import { useElectron } from '@/composables/useElectron'
import { TRANSLATE_GLYPHS as T } from '@/components/common/glyphs.mjs'
import MaterialPicker from '@/components/assistant/MaterialPicker.vue'
import { materialError, textLength } from '@/components/assistant/materials.mjs'
import MarkdownView from './MarkdownView.js'
import PanelMenu from './PanelMenu.vue'
import PanelNote from './PanelNote.vue'
import { inputKeyIntent, shouldCollapse } from './translateSession.mjs'
import { effectiveModel, modelLabel } from './modelDestination.mjs'
import { availableSkills, createAssistantController, createAssistantState, matchSkill, requestsClipboard } from './assistantSession.mjs'

const props = defineProps({
  session: { type: Object, required: true },
  config: { type: Object, required: true },
  llm: { type: Object, required: true },
  modelItems: { type: Array, required: true }
})
const emit = defineEmits(['translate'])
const {
  translatePanel, assistant, openMainSettings,
  startAssistantVoice, stopAssistantVoice, cancelAssistantVoice, onAssistantVoice, getAssistantVoiceState
} = useElectron()
const state = reactive(createAssistantState(props.session))
const controller = createAssistantController(state, { stream: api.streamAssistant, output: translatePanel.output })
const scroller = ref(null)
const input = ref(null)
const modelMenu = ref(null)
const skillMenu = ref(null)
const outputMenu = ref(null)
const picker = ref(false)
const preview = ref(null)
const expanded = ref(false)
const focused = ref(false)
const draft = ref(props.session.instruction || '')
const agent = ref(false)
const skillId = ref('')
const modelId = ref('')
const output = ref('')
const voice = ref('')
const reading = ref(false)
let disposed = false
let unsubscribe
let previous = null

const skills = computed(() => availableSkills(props.config.skills, state))
const matched = computed(() => !skillId.value && !agent.value ? matchSkill(skills.value, draft.value) : null)
const skill = computed(() => matched.value?.skill || skills.value.find(item => item.id === skillId.value))
const last = computed(() => state.turns.at(-1))
const hasSource = computed(() => Boolean(state.text || state.materials.length))
const listening = computed(() => voice.value === 'recording')
const voiceLabel = computed(() => listening.value ? '结束并执行' : '语音指令')
const locked = computed(() => Boolean(state.busy || voice.value || reading.value))
const canSend = computed(() => !locked.value && Boolean(draft.value.trim() || (skill.value &&
  (hasSource.value || last.value?.status === 'done'))))
const suggestions = computed(() => skills.value.slice(0, 4))
const skillItems = computed(() => [
  { value: '', label: last.value ? '继续追问' : '自动识别' },
  ...skills.value.map(item => ({ value: item.id, label: item.name, hint: item.description }))
])
const outputs = computed(() => [
  { value: 'preview', label: '仅预览' },
  { value: 'copy', label: '复制' },
  ...(state.canReplace ? [{ value: 'replace', label: '替换原文' }] : []),
  ...(state.canInsert ? [{ value: 'insert', label: '插入原处' }] : [])
])
const canAutoOutput = computed(() => skill.value && skill.value.id !== 'translate' &&
  !agent.value && !last.value && state.materials.length + Number(Boolean(state.text)) <= 1)
const outputName = computed(() => outputs.value.find(item => item.value === output.value)?.label || '仅预览')
const model = computed(() => {
  const active = !focused.value && !draft.value && !agent.value && last.value
  const current = skill.value || (active && props.config.skills.find(item => item.id === active.skillId))
  return effectiveModel(props.llm.models, modelId.value || (current ? current.model_id : props.config.settings.model_id),
    props.llm.default_model_id)
})
const modelName = computed(() => modelLabel(model.value) ||
  (!props.llm.loaded ? '读取模型…' : props.llm.models.length ? '选择模型' : '未配置模型'))
const placeholder = computed(() => skill.value ? (hasSource.value ? '补充要求（可选）' : '输入内容') :
  last.value ? '接着追问' : '输入指令，或按右侧「錄」说话')
const status = computed(() => {
  if (voice.value) return listening.value ? '正在聆听…' : '正在识别…'
  if (reading.value) return '正在读取剪贴板…'
  if (state.feedback) return state.feedback
  return [last.value?.skillName, state.busy].filter(Boolean).join(' · ')
})

watch(skill, item => {
  const action = item?.output
  output.value = outputs.value.some(item => item.value === action) ? action : 'preview'
}, { immediate: true, flush: 'sync' })

function selectSkill(id) {
  skillId.value = id
  agent.value = false
}

function choose(item) {
  selectSkill(item.id)
  if (canSend.value) void send()
  else {
    void translatePanel.focus()
    input.value?.focus()
  }
}

function toggleAgent() {
  if (agent.value) agent.value = false
  else {
    selectSkill('')
    agent.value = true
  }
}

function openPicker() {
  // 材料搜索和粘贴都需要桌面端实际把键盘焦点交给悬浮窗。
  void translatePanel.focus()
  picker.value = true
}

function remove(i) {
  if (preview.value === state.materials[i]) preview.value = null
  state.materials.splice(i, 1)
}

async function send() {
  if (!canSend.value || disposed) return
  const raw = draft.value.trim()
  const selected = skill.value
  const instruction = matched.value?.instruction ?? raw
  const action = output.value
  state.error = null
  if (skillId.value && !selected) {
    state.error = { message: '该技能不支持当前材料，请重新选择' }
    return
  }
  if (requestsClipboard(instruction) && !state.materials.some(item => item.source === 'clipboard' && item.label === '当前剪贴板')) {
    reading.value = true
    try {
      const text = await assistant.readClipboard()
      if (disposed) return
      if (!text.trim()) throw new Error('剪贴板没有文本')
      const item = { source: 'clipboard', label: '当前剪贴板', text }
      const issue = materialError([...state.materials, item])
      if (issue) {
        state.error = { message: issue }
        return
      }
      state.materials.push(item)
    } catch {
      state.error = { message: '无法读取剪贴板文本，请重新复制' }
      return
    } finally {
      reading.value = false
    }
  }
  if (selected && !skills.value.includes(selected)) {
    state.error = { message: '该技能不支持当前材料，请重新选择' }
    return
  }
  if (selected && !hasSource.value && !instruction && last.value?.status !== 'done') {
    selectSkill(selected.id)
    draft.value = ''
    return
  }
  if (selected?.id === 'translate' && (!hasSource.value || !instruction)) {
    const source = [state.text, ...state.materials.map(item => item.text)].filter(Boolean).join('\n\n')
    emit('translate', source || instruction || last.value?.text, modelId.value || selected.model_id)
    return
  }
  draft.value = ''
  previous = {
    skill: selected,
    instruction: !hasSource.value && selected && !instruction ? '处理上一条回答' : instruction,
    modelId: modelId.value,
    agent: agent.value,
    output: action,
    previewOnly: Boolean(last.value)
  }
  selectSkill('')
  await run(previous)
}

async function run(options) {
  const request = controller.send(options)
  void nextTick(scrollToEnd)
  await request
}

function retry() {
  if (locked.value || !previous) return
  state.turns.pop()
  void run({ ...previous, modelId: modelId.value, previewOnly: true })
}

function handleInput(event) {
  if (inputKeyIntent(event) !== 'send') return
  event.preventDefault()
  void send()
}

async function toggleVoice() {
  const stop = listening.value
  voice.value = stop ? 'finalizing' : 'starting'
  state.error = null
  try {
    if (stop) await stopAssistantVoice()
    else {
      await startAssistantVoice()
      // 窗口刚打开时异步事件订阅可能还没完成。
      if (voice.value === 'starting') {
        const snapshot = await getAssistantVoiceState()
        if (voice.value === 'starting') handleVoice(snapshot)
      }
    }
  } catch (error) {
    voice.value = ''
    state.error = { message: error?.message || String(error || '语音指令失败') }
  }
}

function handleVoice(event) {
  if (disposed || !voice.value) return
  if (event.phase === 'done') {
    voice.value = ''
    if (!event.text?.trim()) return
    draft.value = [draft.value.trim(), event.text.trim()].filter(Boolean).join('\n')
    void send()
  } else if (event.phase === 'error') {
    voice.value = ''
    state.error = { message: event.message || '语音识别失败' }
  } else {
    voice.value = event.phase === 'idle' ? '' : event.phase
  }
}

function focusSelection() {
  if (window.getSelection()?.isCollapsed === false) void translatePanel.focus()
}

function closeMenu() {
  const closed = [skillMenu.value?.close(), modelMenu.value?.close(), outputMenu.value?.close(), picker.value]
  picker.value = false
  return closed.some(Boolean)
}

function scrollToEnd() {
  if (scroller.value) scroller.value.scrollTop = scroller.value.scrollHeight
}

watch(() => last.value?.text, () => {
  const el = scroller.value
  if (el && el.scrollHeight - el.scrollTop - el.clientHeight <= 40) void nextTick(scrollToEnd)
})

watch(draft, () => {
  if (!input.value) return
  input.value.style.height = 'auto'
  input.value.style.height = Math.min(input.value.scrollHeight, 84) + 'px'
}, { flush: 'post' })

onMounted(() => {
  unsubscribe = onAssistantVoice(handleVoice)
  if (props.session.skill_id) {
    selectSkill(props.session.skill_id)
    if (!skill.value) {
      state.error = { message: '该技能不可用，请检查材料或重新选择' }
      return
    }
  }
  if (!props.session.preview && canSend.value) void send()
})

function stop() {
  if (disposed) return
  disposed = true
  controller.stop()
  unsubscribe?.()
  if (voice.value) void cancelAssistantVoice().catch(() => {})
}

onBeforeUnmount(stop)
defineExpose({ closeMenu, stop, busy: locked })
</script>

<style scoped>
.ellipsis { min-width: 0; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.used-sources { padding-bottom: 6px; color: var(--text-3); font-size: var(--fs-cap); overflow-wrap: anywhere; line-height: 1.6; }
.material { display: flex; flex-wrap: wrap; align-items: center; margin: 4px 0; border-radius: var(--r-sm); background: var(--white-veil); }
.material .ui-tbtn { flex: 1; min-width: 0; }
.material small { flex: none; color: var(--text-3); font-size: var(--fs-cap); }
.material .source { width: 100%; padding: 6px 12px 10px; user-select: text; }
.welcome { display: grid; align-content: center; justify-items: center; gap: 16px; min-height: 100%; padding: 12px 4px; }
.welcome.has-source { min-height: 0; gap: 10px; border-top: 1px solid var(--line-soft); }
.welcome h3 { margin: 0; color: var(--text-2); font-size: var(--fs-md); font-weight: 500; }
.has-source h3 { font-size: var(--fs-sm); }
.suggestions, .actions { display: flex; justify-content: center; flex-wrap: wrap; gap: 6px; }
.suggestions .ui-tbtn { max-width: 140px; overflow: hidden; }
.actions { justify-content: flex-start; margin-left: 20px; }
.actions .ui-tbtn, .tools .ui-tbtn { height: 26px; padding: 0 6px; font-size: var(--fs-cap); }
.tools { display: flex; align-items: center; margin: 0 -6px 6px; gap: 2px; }
.tools .ui-tbtn, .tools .menu:last-child { flex: none; }
.tools .dispatch { margin-left: auto; }
.tools .dispatch[aria-pressed='true'] { background: var(--accent-dim); }
.assistant-foot .panel-error { align-items: center; }
.assistant-foot .panel-error p { max-height: 36px; }
.assistant-foot .panel-error .ui-dot, .assistant-foot .panel-error .ui-tbtn { margin-top: 0; }
.assistant-foot .ask-button.is-send:not(:disabled) { color: var(--accent); }
.status { color: var(--text-2); font-size: var(--fs-cap); max-width: 65%; }
@media (max-height: 360px) {
  .ask textarea { max-height: 48px; }
  .welcome { gap: 8px; }
}
</style>
