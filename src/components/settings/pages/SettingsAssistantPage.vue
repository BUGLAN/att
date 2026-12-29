<template>
  <div class="settings-stack">
    <div v-if="failed" class="settings-note warn" role="alert">
      <span>读取助手设置失败</span>
      <BaseButton size="sm" @click="retry">重试</BaseButton>
    </div>
    <template v-else-if="settings" :key="resetKey">
      <section class="settings-section">
        <div class="settings-group">
          <h3 class="settings-group-title">助手</h3>
          <div class="setting-item">
            <div class="setting-info">
              <span class="setting-label">启用落墨助手</span>
              <span class="setting-desc">关闭后仍可使用录音优化和翻译。</span>
            </div>
            <label class="toggle-switch">
              <input
                type="checkbox"
                aria-label="启用落墨助手"
                :checked="settings.enabled"
                :disabled="saving"
                @change="save({ enabled: $event.target.checked })"
              >
              <span class="toggle-slider"></span>
            </label>
          </div>
          <div class="setting-item">
            <div class="setting-info">
              <span class="setting-label">助手模型</span>
              <span class="setting-desc">技能可单独指定模型。</span>
            </div>
            <BaseSelect
              aria-label="助手模型"
              :disabled="saving || !loaded"
              :model-value="settings.model_id || ''"
              @update:model-value="save({ model_id: $event || null })"
            >
              <option value="">{{ defaultLabel }}</option>
              <option v-if="missing" :value="settings.model_id">已删除的模型</option>
              <option v-for="model in models" :key="model.id" :value="model.id">{{ modelLabel(model) }}</option>
            </BaseSelect>
          </div>
          <div v-if="loaded && (!models.length || missing)" class="settings-note warn">
            <span>{{ models.length ? '选定的模型已被删除，请重新选择。' : '请先配置 LLM 服务。' }}</span>
            <BaseButton size="sm" @click="goSection('llm')">去配置</BaseButton>
          </div>
          <div v-else-if="destination" class="settings-note">
            <span v-if="destination.local">助手使用本地模型。</span>
            <span v-else>对话和材料会发给 {{ destination.name }}<template v-if="destination.host">（{{ destination.host }}）</template>。</span>
          </div>
          <div class="setting-item">
            <div class="setting-info"><span class="setting-label">唤起方式</span></div>
            <div class="setting-actions-inline">
              <BaseButton size="sm" @click="goSection('hotkey')">快捷键</BaseButton>
              <BaseButton size="sm" @click="goSection('translate')">划词助手</BaseButton>
              <BaseButton size="sm" @click="goSection('presets')">技能管理</BaseButton>
            </div>
          </div>
        </div>
      </section>
      <section class="settings-section">
        <div class="settings-group">
          <h3 class="settings-group-title">自动查询</h3>
          <div v-for="item in permissions" :key="item.key" class="setting-item">
            <div class="setting-info"><span class="setting-label">{{ item.label }}</span></div>
            <label class="toggle-switch">
              <input
                type="checkbox"
                :aria-label="item.label"
                :checked="settings[item.key]"
                :disabled="saving"
                @change="save({ [item.key]: $event.target.checked })"
              >
              <span class="toggle-slider"></span>
            </label>
          </div>
          <div class="settings-note">
            <span>仅按本轮指令的范围查询，正文会发给模型。关闭时仍可手动添加。</span>
          </div>
          <div class="setting-item">
            <div class="setting-info"><span class="setting-label">每次任务最多调用工具</span></div>
            <BaseSelect
              aria-label="每次任务最多调用工具"
              :model-value="settings.max_calls"
              :disabled="saving"
              @update:model-value="save({ max_calls: Number($event) })"
            >
              <option v-for="n in 16" :key="n" :value="n">{{ n }} 次</option>
            </BaseSelect>
          </div>
        </div>
      </section>
    </template>
    <p v-else class="ui-meta">正在读取助手设置…</p>
  </div>
</template>

<script setup>
import { computed, inject, onMounted, ref } from 'vue'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseSelect from '@/components/common/BaseSelect.vue'
import { effectiveModel, modelDestination, modelLabel } from '@/components/translate/modelDestination.mjs'
import { useAssistantSettings } from '@/composables/useAssistantSettings'
import { useSettingsStore } from '@/stores/settings'
import { SETTINGS_CTX } from '../settingsContext.js'

const { goSection } = inject(SETTINGS_CTX)
const { settings, saving, failed, resetKey, save, retry } = useAssistantSettings()
const permissions = [
  { key: 'allow_records', label: '允许查询录音记录' },
  { key: 'allow_clipboard', label: '允许查询剪贴板历史' }
]
const store = useSettingsStore()
const loaded = ref(false)
const models = computed(() => store.llmModels)
const selected = computed(() => effectiveModel(models.value, settings.value?.model_id, store.llmDefaultModelId))
const missing = computed(() => loaded.value && settings.value?.model_id && !selected.value)
const defaultLabel = computed(() => {
  const model = effectiveModel(models.value, '', store.llmDefaultModelId)
  return model ? `跟随默认模型（${modelLabel(model)}）` : '跟随默认模型'
})
const destination = computed(() => {
  const profile = store.llmProfiles.find((item) => item.id === selected.value?.profile_id)
  return modelDestination(profile, store.llmProviders)
})
onMounted(async () => {
  await Promise.allSettled([store.loadLLMState(), store.loadLLMProviders()])
  loaded.value = true
})
</script>
