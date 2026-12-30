<template>
  <!-- 划词图标与短提示共用这个窗口：view 由桌面端推送，悬停也由桌面端按系统光标判断 -->
  <div v-if="view?.kind === 'icon'" ref="row" class="chip-row" :class="`is-${view.side}`">
    <div v-if="view.toolbar" class="chip-toolbar" role="toolbar" aria-label="处理选中文字">
      <button
        v-for="(skill, i) in toolbar"
        :key="skill.id"
        type="button"
        :class="{ 'is-hover': index === i }"
        :aria-label="skill.name"
        @click="translateIcon.click(skill.id, view.sequence)"
      >{{ skill.name }}</button>
    </div>
    <button
      v-else
      type="button"
      class="chip-icon"
      :class="{ 'is-hover': hovered }"
      :aria-label="label"
      @click="translateIcon.click(single.id, view.sequence)"
    >
      <span class="chip-glyph">{{ glyph }}</span>
    </button>
    <span v-if="!view.toolbar" class="chip-tip" :class="{ 'is-shown': hovered }" aria-hidden="true">{{ label }}</span>
  </div>
  <div v-else-if="view?.kind === 'notice'" class="chip-notice" role="status">
    <span>{{ view.text }}</span>
  </div>
</template>

<script setup>
import { computed, onMounted, ref, watch } from 'vue'
import { useElectron } from '@/composables/useElectron'

const { translateIcon } = useElectron()
const view = ref(null)
const row = ref(null)

// 只回报本次视图是否完成布局，不发送文本、坐标或模型信息。
watch(view, (next, _, cleanup) => {
  if (next?.kind !== 'icon') return
  const frame = requestAnimationFrame(() => {
    const box = row.value?.querySelector('button')?.getBoundingClientRect()
    translateIcon.rendered(next.sequence, !document.hidden, Boolean(box?.width && box?.height))
      .catch(() => console.warn('[划词] 图标布局回执失败'))
  })
  cleanup(() => cancelAnimationFrame(frame))
}, { flush: 'post' })
const hovered = ref(false)
const index = ref(-1)
const toolbar = computed(() => [...(view.value.skills || []), { id: '', name: '更多' }])
const single = computed(() => view.value.skills?.[0] || { id: 'translate', name: '翻译' })
const label = computed(() => view.value?.candidate ? '点击获取选中文字' :
  single.value.id === 'translate' ? '翻译选中文本' : single.value.name)
const glyph = computed(() => {
  if (!single.value.id) return '墨'
  if (single.value.icon) return single.value.icon
  return single.value.id === 'translate' ? '譯' : Array.from(single.value.name)[0] || '墨'
})

onMounted(async () => {
  let pushed = false
  translateIcon.onIndex((i) => { index.value = i })
  translateIcon.onHover((inside) => {
    hovered.value = Boolean(inside)
  })
  translateIcon.onView((next) => {
    pushed = true
    index.value = -1
    hovered.value = false
    view.value = next
  })
  // 窗口第一次创建时页面加载晚于推送：补拉一次，但不盖掉已经收到的
  const current = await translateIcon.getView()
  if (!pushed) view.value = current
})
</script>

<style scoped>
.chip-row {
  display: flex;
  align-items: center;
  gap: 8px;
  height: 100%;
  padding: 0 12px;
}

.chip-row.is-left { flex-direction: row-reverse; }

.chip-icon,
.chip-toolbar,
.chip-tip,
.chip-notice span {
  border: 1px solid var(--chip-line);
  background: var(--chip-bg);
  box-shadow: var(--chip-shadow);
}

.chip-icon {
  display: grid;
  place-items: center;
  flex: none;
  width: 28px;
  height: 28px;
  padding: 0;
  border-radius: var(--r-sm);
  color: var(--chip-ink);
  cursor: pointer;
  animation: chip-in 140ms cubic-bezier(0.2, 0.9, 0.3, 1.2);
  transition: background-color var(--t-fast) var(--ease), color var(--t-fast) var(--ease);
}

/* 命中区与桌面端一致，每项 58×28，边框不占宽度。 */
.chip-toolbar {
  display: flex;
  flex: none;
  overflow: hidden;
  border: 0;
  border-radius: var(--r-sm);
}

.chip-toolbar button {
  width: 58px;
  height: 28px;
  padding: 0 4px;
  border: 0;
  background: none;
  color: var(--chip-text);
  font: inherit;
  font-size: 12px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  cursor: pointer;
}
.chip-toolbar button + button { box-shadow: inset 1px 0 var(--chip-line); }
.chip-toolbar button:last-child { color: var(--chip-ink); }
.chip-toolbar button.is-hover,
.chip-icon.is-hover {
  background: var(--chip-hover-bg);
  color: var(--chip-hover-ink);
}

.chip-glyph {
  padding-bottom: 0.06em;
  font-family: var(--font-seal);
  font-weight: 900;
  font-size: 17px;
  line-height: 1;
}

.chip-tip {
  overflow: hidden;
  text-overflow: ellipsis;
  padding: 4px 8px;
  border-radius: var(--r-sm);
  color: var(--chip-text);
  font-size: var(--fs-cap);
  line-height: 16px;
  white-space: nowrap;
  opacity: 0;
  transition: opacity var(--t-fast) var(--ease);
}

.chip-tip.is-shown { opacity: 1; }

.chip-notice {
  display: grid;
  justify-items: center;
  align-items: start;
  height: 100%;
  padding: 4px 8px;
}

.chip-notice span {
  display: -webkit-box;
  max-width: 100%;
  padding: 6px 12px;
  border-radius: var(--r-sm);
  color: var(--chip-text);
  font-size: var(--fs-cap);
  line-height: 18px;
  overflow: hidden;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  animation: chip-in 140ms ease-out;
}

@keyframes chip-in { from { opacity: 0; transform: scale(0.8); } }
</style>
