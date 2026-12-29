<template>
  <div ref="dialog" class="picker" role="dialog" aria-modal="true" aria-label="添加材料" @keydown.stop="onKey">
    <header>
      <strong>添加材料</strong>
      <button type="button" class="ui-tbtn" @click="emit('close')">取消</button>
    </header>
    <nav class="ui-tabs" aria-label="材料来源">
      <button
        v-for="(label, key) in sources"
        :key="key"
        type="button"
        :class="{ 'is-on': source === key }"
        :aria-pressed="source === key"
        @click="switchSource(key)"
      >{{ label }}</button>
    </nav>

    <template v-if="history">
      <label class="ui-search">
        <input
          ref="search"
          v-model="query"
          type="search"
          :placeholder="source === 'record' ? '搜索原始稿或优化稿' : '搜索文本、链接和长文本'"
          :aria-label="`搜索${sources[source]}`"
        >
      </label>
      <div class="entries">
        <span v-if="busy" class="ui-meta" role="status">正在读取…</span>
        <button v-else-if="error" type="button" class="ui-tbtn" @click="load">{{ error }} · 重试</button>
        <span v-else-if="!rows.length" class="ui-meta">本页没有可添加的文本</span>
        <div v-for="options in rows" :key="options[0].id" class="entry">
          <label>
            <input
              type="checkbox"
              :checked="selected(active(options))"
              :disabled="alreadyAdded(active(options))"
              @change="toggle(active(options))"
            >
            <span>
              <span class="ui-meta">
                {{ active(options).label }}
                <template v-if="alreadyAdded(active(options))"> · 已添加</template>
              </span>
              <span class="excerpt">{{ active(options).text.slice(0, 220) }}</span>
            </span>
          </label>
          <button
            v-if="options.length > 1"
            type="button"
            class="ui-tbtn is-line"
            @click="flip(options)"
          >{{ active(options) === options[0] ? '用原始稿' : '用优化稿' }}</button>
        </div>
      </div>
      <div v-if="pages > 1" class="pages">
        <button class="ui-tbtn" type="button" :disabled="page <= 1 || busy" @click="page--">上一页</button>
        <span class="ui-meta">{{ page }} / {{ pages }}</span>
        <button class="ui-tbtn" type="button" :disabled="page >= pages || busy" @click="page++">下一页</button>
      </div>
    </template>

    <template v-else-if="source === 'text'">
      <div class="text-tools">
        <button type="button" class="ui-tbtn is-line" :disabled="busy || !!draft" @click="readClipboard">
          读取当前剪贴板
        </button>
        <button type="button" class="ui-tbtn" :disabled="busy || !draft" @click="clearDraft">清空</button>
      </div>
      <textarea
        ref="editor"
        v-model="draft"
        aria-label="手动粘贴文本"
        placeholder="在这里输入或粘贴文本"
        :disabled="busy"
        @input="fromClipboard = false; error = ''"
      ></textarea>
      <div class="text-tools">
        <span class="ui-meta">{{ error || `${textLength(draft)} / ${TEXT_LIMIT} 字` }}</span>
        <button type="button" class="ui-tbtn" :disabled="!draft.trim() || !!issue" @click="stageDraft">再加一段</button>
      </div>
    </template>

    <div v-else class="entries">
      <span v-if="!pending.length" class="ui-meta">尚未选择材料</span>
      <div v-for="(item, i) in pending" :key="i" class="entry">
        <div class="review">
          <span class="ui-meta">{{ item.label }} · {{ textLength(item.text) }} 字</span>
          <span class="excerpt">{{ item.text.slice(0, 220) }}</span>
        </div>
        <button type="button" class="ui-tbtn" @click="remove(i)">移除</button>
      </div>
    </div>

    <span v-if="issue" class="warning" role="alert">{{ issue }}</span>
    <footer>
      <button type="button" class="ui-tbtn" :class="{ 'is-gold': source === 'review' }" @click="switchSource('review')">
        已选 {{ pending.length }} 条
      </button>
      <BaseButton variant="solid" size="sm" :disabled="!pending.length || !!issue" @click="add">添加到对话</BaseButton>
    </footer>
  </div>
</template>

<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue'
import { api } from '@/api/client'
import { useElectron } from '@/composables/useElectron'
import BaseButton from '@/components/common/BaseButton.vue'
import { materialChoices, materialError, textLength, TEXT_LIMIT } from './materials.mjs'

const props = defineProps({
  settings: Object,
  materials: { type: Array, default: () => [] }
})
const emit = defineEmits(['add', 'close'])
const { assistant } = useElectron()

// 查询仅供用户手动选择，模型自动查询的权限不影响这里。
const sources = { record: '录音记录', clipboard: '剪贴板历史', text: '粘贴文本' }
const source = ref('record')
const history = computed(() => source.value === 'record' || source.value === 'clipboard')
const query = ref('')
const page = ref(1)
const pages = ref(1)
const rows = shallowRef([])
const busy = ref(false)
const error = ref('')
const dialog = ref(null)
const search = ref(null)
const editor = ref(null)
const pageSize = 20
let seq = 0
let timer
let previousFocus

const chosen = ref([])
const rawIds = ref(new Set())
const draft = ref('')
const fromClipboard = ref(false)
const draftMaterial = computed(() => fromClipboard.value
  ? { source: 'clipboard', label: '当前剪贴板', text: draft.value }
  : { source: 'text', label: '粘贴文本', text: draft.value })
const pending = computed(() => draft.value.trim() ? [...chosen.value, draftMaterial.value] : chosen.value)
const issue = computed(() => materialError([...props.materials, ...pending.value]))

function switchSource(key) {
  if (key === source.value) return
  source.value = key
  query.value = ''
  page.value = 1
  nextTick(() => (search.value || editor.value)?.focus())
}

function active(options) {
  return options.length > 1 && rawIds.value.has(options[0].id) ? options[1] : options[0]
}

function sameEntry(a, b) {
  return a.id === b.id && a.source === b.source
}

function alreadyAdded(item) {
  return props.materials.some((other) => sameEntry(other, item) && other.text === item.text)
}

function selected(item) {
  return chosen.value.some((other) => sameEntry(other, item))
}

function toggle(item) {
  if (selected(item)) chosen.value = chosen.value.filter((other) => !sameEntry(other, item))
  else chosen.value.push(item)
}

function flip(options) {
  const { id } = options[0]
  if (!rawIds.value.delete(id)) rawIds.value.add(id)
  const item = active(options)
  const index = chosen.value.findIndex((other) => sameEntry(other, item))
  if (index === -1) return
  if (alreadyAdded(item)) chosen.value.splice(index, 1)
  else chosen.value[index] = item
}

function remove(index) {
  if (index < chosen.value.length) chosen.value.splice(index, 1)
  else clearDraft()
}

function clearDraft() {
  draft.value = ''
  fromClipboard.value = false
  error.value = ''
}

function stageDraft() {
  chosen.value.push(draftMaterial.value)
  clearDraft()
  editor.value.focus()
}

function add() {
  if (!pending.value.length || issue.value) return
  for (const item of pending.value) emit('add', item)
  emit('close')
}

async function readClipboard() {
  const token = ++seq
  busy.value = true
  try {
    const text = await assistant.readClipboard()
    if (token !== seq) return
    if (!text?.trim()) {
      error.value = '剪贴板没有可用文本'
      return
    }
    fromClipboard.value = true
    error.value = ''
    draft.value = text
  } catch {
    if (token === seq) error.value = '读取剪贴板失败'
  } finally {
    if (token === seq) busy.value = false
  }
}

async function load() {
  const token = ++seq
  const needle = query.value.trim()
  busy.value = true
  error.value = ''
  try {
    const result = source.value === 'record'
      ? await api.searchRecords({ q: needle, page: page.value, page_size: pageSize })
      : await api.getClipboardItems({
          query: needle, item_type: 'text,code,link', offset: (page.value - 1) * pageSize,
          limit: pageSize, with_total: true
        })
    if (token !== seq) return
    rows.value = materialChoices(source.value, result.items)
    pages.value = Math.max(1, Math.ceil(result.total / pageSize))
    if (page.value > pages.value) page.value = pages.value
  } catch {
    if (token === seq) error.value = '加载失败'
  } finally {
    if (token === seq) busy.value = false
  }
}

watch(query, () => { page.value = 1 })
watch([source, page, query], ([, , q], [, , oldQuery]) => {
  seq++
  clearTimeout(timer)
  error.value = ''
  rows.value = []
  pages.value = 1
  busy.value = history.value
  if (history.value) timer = setTimeout(load, q && q !== oldQuery ? 200 : 0)
}, { immediate: true })

function onKey(event) {
  if (event.isComposing || event.keyCode === 229) return
  if (event.key === 'Escape') {
    event.preventDefault()
    emit('close')
  } else if (event.key === 'Tab') {
    const fields = dialog.value.querySelectorAll('button:enabled, input:enabled, textarea:enabled')
    const first = fields[0]
    const last = fields[fields.length - 1]
    if (event.target === (event.shiftKey ? first : last)) {
      event.preventDefault()
      const target = event.shiftKey ? last : first
      target.focus()
    }
  }
}

onMounted(() => {
  previousFocus = document.activeElement
  search.value.focus()
})
onBeforeUnmount(() => {
  seq++
  clearTimeout(timer)
  previousFocus?.focus()
})
</script>

<style scoped>
.picker {
  position: absolute;
  inset: 0;
  z-index: 12;
  display: flex;
  flex-direction: column;
  gap: var(--s-2);
  padding: var(--s-3);
  overflow: auto;
  color: var(--text-1);
  background: var(--bg-surface);
  font-size: var(--fs-sm);
}
header, footer, .text-tools, .pages, .entry {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--s-2);
}
.ui-tabs { gap: var(--s-3); }
.ui-tabs > button { font-size: var(--fs-sm); padding: var(--s-1) 0; }
.ui-search { flex: none; width: 100%; height: 30px; }
.pages { justify-content: center; }
.entries, textarea {
  flex: 1;
  min-height: 64px;
  overflow: auto;
}
.entry { padding: var(--s-2) 0; border-bottom: 1px solid var(--line-soft); }
.entry label { display: flex; align-items: center; gap: var(--s-2); min-width: 0; cursor: pointer; }
.entry input { flex: none; accent-color: var(--accent); }
.entry label > span, .review { min-width: 0; }
.entry .ui-tbtn { flex: none; }
.excerpt {
  display: -webkit-box;
  overflow: hidden;
  overflow-wrap: anywhere;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  line-height: 1.5;
}
.warning { color: var(--warn); font-size: var(--fs-cap); }
textarea {
  resize: none;
  padding: var(--s-2);
  font: inherit;
  line-height: 1.6;
  color: var(--text-1);
  background: var(--bg-card);
  border: 1px solid var(--line-strong);
  border-radius: var(--r-sm);
}
textarea:focus { outline: 1px solid var(--accent); }
textarea, input { user-select: text; }
</style>
