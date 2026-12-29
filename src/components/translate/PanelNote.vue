<template>
  <!-- 一段内容：左侧一个旁注字说明它是什么，右侧单独复制 -->
  <section class="note" :class="`note-${kind}`" :aria-label="label">
    <span class="note-mark" :class="{ 'is-busy': busy }" aria-hidden="true">{{ glyph }}</span>
    <div class="note-body"><slot /></div>
    <button
      v-if="copyText"
      type="button"
      class="ui-gbtn note-copy"
      :class="{ 'is-copied': copied, 'is-failed': failed }"
      :data-tip="copied ? '已复制' : `复制${label}`"
      :aria-label="copied ? '已复制' : `复制${label}`"
      @click="copy"
    >{{ copied ? '成' : failed ? '敗' : '複' }}</button>
  </section>
</template>

<script setup>
import { onBeforeUnmount, ref } from 'vue'
import { useElectron } from '@/composables/useElectron'

const props = defineProps({
  kind: { type: String, required: true },
  glyph: { type: String, required: true },
  label: { type: String, required: true },
  copyText: { type: String, default: '' },
  busy: { type: Boolean, default: false }
})

const FEEDBACK_MS = 1200
const { clipboard } = useElectron()
const copied = ref(false)
const failed = ref(false)
let timer = 0

async function copy() {
  clearTimeout(timer)
  try {
    await clipboard.writeText(props.copyText)
    copied.value = true
    failed.value = false
  } catch (error) {
    console.error('[Translate] 写入剪贴板失败:', error?.message || error)
    copied.value = false
    failed.value = true
  }
  timer = setTimeout(() => {
    copied.value = false
    failed.value = false
  }, FEEDBACK_MS)
}

onBeforeUnmount(() => clearTimeout(timer))
</script>

<style scoped>
.note {
  display: grid;
  grid-template-columns: 18px minmax(0, 1fr) 26px;
  gap: 0 10px;
  padding: 10px 0;
}

.note-mark {
  padding-top: 5px;
  color: var(--text-3);
  font-family: var(--font-seal);
  font-weight: 900;
  font-size: 14px;
  line-height: 1;
  text-align: center;
}

.note-translation .note-mark,
.note-answer .note-mark { color: var(--accent); }
.note-mark.is-busy { animation: ui-pulse 1.4s var(--ease) infinite; }

.note-body { grid-column: 2; min-width: 0; user-select: text; cursor: text; }

.note-copy { grid-column: 3; width: 26px; height: 26px; opacity: 0.7; }
.note-copy[data-hover] { opacity: 1; }
.note .note-copy.is-copied.ui-gbtn { color: var(--ok); opacity: 1; }
.note .note-copy.is-failed.ui-gbtn { color: var(--err); opacity: 1; }

@media (prefers-reduced-motion: reduce) {
  .note-mark.is-busy { animation: none; }
}
</style>
