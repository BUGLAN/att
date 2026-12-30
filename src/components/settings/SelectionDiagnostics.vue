<template>
  <section class="settings-section">
    <div class="settings-group">
      <h3 class="settings-group-title">划词检测</h3>
      <div class="setting-item detection">
        <div class="setting-info">
          <span class="setting-label">在其他应用中选中文字</span>
          <span class="setting-desc">检测只显示最近一次划词的状态，不显示正文，不触发复制或翻译。原有划词设置仍然生效。</span>
        </div>
        <BaseButton size="sm" :aria-pressed="enabled" @click="enabled = !enabled">
          {{ enabled ? '停止检测' : '开始检测' }}
        </BaseButton>
      </div>
      <div v-if="enabled || latest || failed" class="results">
        <p role="status" class="setting-label" :title="status">
          <span v-if="latest" class="ui-meta">状态 #{{ latest.sequence }} · </span>{{ status }}
        </p>
        <dl>
          <div v-for="[label, value] in rows" :key="label">
            <dt>{{ label }}</dt>
            <dd :title="value">{{ value ?? '—' }}</dd>
          </div>
        </dl>
      </div>
    </div>
  </section>
</template>

<script setup>
import { computed } from 'vue'
import BaseButton from '@/components/common/BaseButton.vue'
import { useElectron } from '@/composables/useElectron'
import { useSelectionDiagnostics } from './useSelectionDiagnostics.mjs'

const { getSelectionDiagnostics } = useElectron()
const { enabled, latest, failed } = useSelectionDiagnostics(getSelectionDiagnostics)
const status = computed(() => {
  if (failed.value) return '读取划词状态失败，请重新开始检测。'
  if (!latest.value) return '等待划词…'
  return latest.value.reason || '最近一次划词'
})
const rows = computed(() => {
  const data = latest.value || {}
  return [
    ['应用', data.app], ['手势', data.gesture],
    ['系统读取', data.native], ['剪贴板', data.clipboard],
    ['复制', data.copy], ['取词方式', data.strategy],
    ['字符数', data.chars], ['耗时', data.elapsed_ms == null ? null : `${data.elapsed_ms} 毫秒`]
  ]
})
</script>

<style scoped>
.detection {
  grid-template-columns: minmax(0, 1fr) auto;
}

.results {
  padding: var(--s-3) var(--s-4);
  font-size: var(--fs-sm);
  line-height: 1.6;
  font-variant-numeric: tabular-nums;
}

/* 保持等待、检测及多次刷新时的行高相同，避免挤动下方设置。 */
.results p,
dd {
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}

dl {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: var(--s-1) var(--s-4);
  margin-top: var(--s-2);
}

dl > div {
  display: grid;
  grid-template-columns: 5em minmax(0, 1fr);
}

dt { color: var(--text-3); }
dd { color: var(--text-1); }

@container settings-main (max-width: 580px) {
  dl { grid-template-columns: minmax(0, 1fr); }
}
</style>
