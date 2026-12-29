<template>
  <!-- 悬浮窗里的下拉菜单：窗口平时不接收焦点，系统的 <select> 在这种窗口里弹不稳，所以自己画 -->
  <div ref="root" class="menu" :class="[`is-${placement}`, { 'is-open': open, 'is-end': end }]">
    <button
      type="button"
      class="menu-trigger"
      :disabled="disabled || !items.length"
      :data-tip="open ? '' : title"
      :aria-label="title"
      aria-haspopup="menu"
      :aria-expanded="open"
      @click="toggle"
    >
      <slot />
      <svg viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="M3 4.8 6 7.8l3-3" /></svg>
    </button>
    <div v-if="open" class="menu-list" role="menu" :aria-label="title" :style="{ maxHeight }">
      <button
        v-for="item in items"
        :key="item.value"
        type="button"
        role="menuitemradio"
        :aria-checked="item.value === value"
        :class="{ 'is-on': item.value === value }"
        @click="choose(item)"
      >
        <span>{{ item.label }}</span>
        <small v-if="item.hint">{{ item.hint }}</small>
      </button>
    </div>
  </div>
</template>

<script setup>
import { onBeforeUnmount, ref, watch } from 'vue'

defineProps({
  items: { type: Array, required: true },
  value: { type: String, default: '' },
  title: { type: String, default: '' },
  placement: { type: String, default: 'bottom' },
  end: { type: Boolean, default: false },
  disabled: { type: Boolean, default: false }
})
const emit = defineEmits(['select'])

const root = ref(null)
const open = ref(false)
const maxHeight = ref('')

function toggle() {
  if (!open.value) {
    const box = root.value.getBoundingClientRect()
    const space = root.value.classList.contains('is-top') ? box.top : window.innerHeight - box.bottom
    maxHeight.value = `${Math.min(324, space - 28)}px`
  }
  open.value = !open.value
}

function close() {
  const was = open.value
  open.value = false
  return was
}

function choose(item) {
  open.value = false
  emit('select', item.value)
}

function onPointerDown(event) {
  if (!root.value?.contains(event.target)) close()
}

watch(open, (isOpen) => {
  if (isOpen) document.addEventListener('pointerdown', onPointerDown, true)
  else document.removeEventListener('pointerdown', onPointerDown, true)
})
onBeforeUnmount(() => document.removeEventListener('pointerdown', onPointerDown, true))

// close() 返回收起前是否开着：Esc 先收菜单，再收窗口
defineExpose({ close })
</script>

<style scoped>
.menu { position: relative; min-width: 0; }

.menu-trigger {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  max-width: 100%;
  height: 26px;
  padding: 0 6px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--text-2);
  font: inherit;
  font-size: var(--fs-cap);
  white-space: nowrap;
  cursor: pointer;
  transition: background-color var(--t-fast) var(--ease), color var(--t-fast) var(--ease);
}

.menu-trigger[data-hover],
.is-open > .menu-trigger { background: var(--white-tint); color: var(--text-1); }
.menu-trigger:disabled { cursor: default; }
.menu-trigger:focus-visible { outline: none; box-shadow: var(--focus-ring); }
.menu-trigger svg { flex: none; width: 12px; height: 12px; stroke: currentColor; stroke-width: 1.4; stroke-linecap: round; stroke-linejoin: round; }

.menu-list {
  position: absolute;
  z-index: 10;
  left: 0;
  min-width: 140px;
  max-width: 280px;
  max-height: min(324px, calc(100vh - 110px));
  padding: 4px;
  overflow-y: auto;
  border: 1px solid var(--line-strong);
  border-radius: var(--r-md);
  background: var(--bg-card);
  box-shadow: var(--e-2);
}

.is-bottom .menu-list { top: calc(100% + 4px); }
.is-top .menu-list { bottom: calc(100% + 4px); }
.is-end .menu-list { left: auto; right: 0; }

.menu-list button {
  display: flex;
  align-items: baseline;
  gap: 8px;
  width: 100%;
  padding: 6px 8px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: var(--text-1);
  font: inherit;
  font-size: var(--fs-sm);
  text-align: left;
  white-space: nowrap;
  cursor: pointer;
}

.menu-list button span { overflow: hidden; text-overflow: ellipsis; }
.menu-list button[data-hover] { background: var(--bg-hover); }
.menu-list button:focus-visible { outline: none; background: var(--bg-hover); }
.menu-list button.is-on { color: var(--accent-hi); }
.menu-list small { max-width: 55%; margin-left: auto; overflow: hidden; text-overflow: ellipsis; color: var(--text-3); font-size: 11px; }
</style>
