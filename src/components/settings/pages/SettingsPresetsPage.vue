<template>
  <div class="settings-stack">
    <section class="settings-section">
      <div class="settings-group">
        <div class="skill-head">
          <h3 class="settings-group-title">全部技能</h3>
          <BaseButton size="sm" variant="ghost" @click="goSection('hotkey')">快捷键</BaseButton>
          <BaseButton size="sm" variant="ghost" @click="goSection('translate')">划词工具栏</BaseButton>
          <BaseButton size="sm" variant="solid" :disabled="busy || !!error" @click="openEditor()">新增技能</BaseButton>
        </div>
        <div class="skill-filters">
          <BaseInput v-model="query" :disabled="sorting" type="search" size="sm" placeholder="搜索名称、描述或关键词" aria-label="搜索技能" />
          <BaseSelect v-model="filter" :disabled="sorting" size="sm" aria-label="筛选技能">
            <option value="all">全部</option>
            <option value="favorite">常用</option>
            <option value="custom">自定义</option>
            <option value="preset">录音预设</option>
            <option value="disabled">已停用</option>
          </BaseSelect>
          <BaseButton size="sm" :active="sorting" :disabled="busy || !!error" @click="toggleSort">
            {{ sorting ? '完成' : '排序' }}
          </BaseButton>
        </div>
        <p v-if="error" class="settings-note warn" role="alert">
          {{ error }}
          <BaseButton size="sm" :disabled="busy" @click="refresh(true)">重试</BaseButton>
        </p>
        <p v-else-if="!visible.length" class="setting-desc">{{ busy ? '正在读取技能…' : '没有符合条件的技能。' }}</p>
        <p v-else-if="sorting" class="setting-desc hint">常用技能排在前面，可在各组内调整顺序。</p>
        <div v-for="(skill, i) in visible" :key="skill.id" class="setting-item skill">
          <button
            class="star" type="button" :aria-pressed="skill.favorite" :disabled="busy"
            :aria-label="(skill.favorite ? '取消常用 ' : '设为常用 ') + skill.name"
            :title="skill.favorite ? '取消常用' : '设为常用'"
            @click="update({ [skill.id]: { favorite: !skill.favorite } })"
          >{{ skill.favorite ? '★' : '☆' }}</button>
          <div class="setting-info">
            <div class="setting-label skill-name">
              <span :title="skill.name">{{ skill.name }}</span>
              <BaseBadge v-if="skill.id === selectedPresetId" tone="accent">录音默认</BaseBadge>
              <BaseBadge v-if="skill.id === form.rewrite_preset_id" tone="neutral">选区优化</BaseBadge>
              <BaseBadge v-if="!skill.is_builtin" tone="neutral">自定义</BaseBadge>
            </div>
            <span class="setting-desc excerpt">{{ skill.description || presetExcerpt(skill.prompt) }}</span>
          </div>
          <div v-if="sorting" class="skill-actions">
            <BaseButton
              v-for="offset in [-1, 1]" :key="offset" variant="ghost" size="sm"
              :disabled="busy || visible[i + offset]?.favorite !== skill.favorite"
              :aria-label="(offset < 0 ? '上移 ' : '下移 ') + skill.name"
              @click="update(moveSkill(skills, skill, offset))"
            >{{ offset < 0 ? '上移' : '下移' }}</BaseButton>
          </div>
          <div v-else class="skill-actions">
            <BaseButton
              v-if="skill.is_preset && skill.inputs.includes('recording') && skill.enabled && skill.id !== selectedPresetId"
              variant="ghost" size="sm" :disabled="busy" @click="setDefault(skill.id)"
            >设为默认</BaseButton>
            <BaseButton v-if="!skill.is_builtin" variant="ghost" size="sm" :disabled="busy" @click="askDelete(skill)">删除</BaseButton>
            <BaseButton size="sm" :disabled="busy" @click="openEditor(skill)">{{ skill.is_builtin ? '查看' : '编辑' }}</BaseButton>
            <label class="toggle-switch">
              <input
                type="checkbox" :checked="skill.enabled" :aria-label="'启用 ' + skill.name"
                :disabled="busy" @click.prevent="toggleEnabled(skill)"
              >
              <span class="toggle-slider"></span>
            </label>
          </div>
        </div>
      </div>
    </section>
    <Teleport to="body">
      <SkillEditor v-if="app.modals.skillEditor" :skill="current" :skills="skills" @saved="refresh" />
    </Teleport>
    <ConfirmDialog
      v-model="showDelete"
      :title="pendingDelete ? `删除技能「${pendingDelete.name}」？` : '删除技能？'"
      :description="deleteDescription"
      confirm-text="删除"
      tone="danger"
      :loading="busy"
      @confirm="confirmDelete"
    />
  </div>
</template>

<script setup>
import { computed, inject, onBeforeUnmount, onMounted, ref } from 'vue'
import { api } from '@/api/client'
import BaseBadge from '@/components/common/BaseBadge.vue'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseInput from '@/components/common/BaseInput.vue'
import BaseSelect from '@/components/common/BaseSelect.vue'
import ConfirmDialog from '@/components/common/ConfirmDialog.vue'
import { useAppStore } from '@/stores/app'
import { useSettingsStore } from '@/stores/settings'
import { useElectron } from '@/composables/useElectron'
import SkillEditor from '../SkillEditor.vue'
import { describeDeleteImpact, presetExcerpt } from '../presetLogic.mjs'
import { moveSkill } from '../skillLogic.mjs'
import { SETTINGS_CTX } from '../settingsContext.js'

const { form, allPresets, selectedPresetId, deletePreset, goSection } = inject(SETTINGS_CTX)
const app = useAppStore()
const store = useSettingsStore()
const { tray } = useElectron()
const skills = ref([])
const current = ref()
const busy = ref(false)
const error = ref('')
const filter = ref('all')
const query = ref('')
const sorting = ref(false)
const pendingDelete = ref(null)
const showDelete = ref(false)
const deleteDescription = computed(() => describeDeleteImpact(pendingDelete.value, {
  defaultPresetId: selectedPresetId.value,
  rewritePresetId: form.value.rewrite_preset_id
}, allPresets.value))

const visible = computed(() => {
  const search = query.value.trim().toLowerCase()
  return skills.value.filter(skill => {
    if (filter.value === 'custom' && skill.is_builtin) return false
    if (filter.value === 'favorite' && !skill.favorite) return false
    if (filter.value === 'preset' && (!skill.is_preset || !skill.inputs.includes('recording'))) return false
    if (filter.value === 'disabled' && skill.enabled) return false
    return [skill.name, skill.description, ...skill.keywords].some(value => value.toLowerCase().includes(search))
  })
})

function toggleSort() {
  query.value = ''
  filter.value = 'all'
  sorting.value = !sorting.value
}

async function setDefault(id) {
  busy.value = true
  try {
    await store.setDefaultPreset(id)
  } catch (e) {
    app.showToast(e.message || '切换默认预设失败', { tone: 'error' })
  } finally {
    busy.value = false
  }
}

function openEditor(skill) {
  current.value = skill
  app.openModal('skillEditor')
}

async function refresh(reloadPresets = false) {
  busy.value = true
  error.value = ''
  try {
    if (reloadPresets) {
      tray.updateMenu()
      await store.loadPresets()
    }
    skills.value = (await api.getAssistantConfig()).skills
  } catch (e) {
    error.value = e.message || '读取技能失败'
  } finally {
    busy.value = false
  }
}

async function update(patch, reloadPresets = false) {
  busy.value = true
  try {
    await api.saveSettings({ skills: patch })
    await refresh(reloadPresets)
  } catch (e) {
    app.showToast(e.message || '保存技能失败', { tone: 'error' })
  } finally {
    busy.value = false
  }
}

function toggleEnabled(skill) {
  if (skill.enabled && [selectedPresetId.value, form.value.rewrite_preset_id].includes(skill.id)) {
    app.showToast('该预设正在使用，请先在「输出与优化」更换预设。', { tone: 'error' })
    return
  }
  update({ [skill.id]: { enabled: !skill.enabled } }, skill.is_preset)
}

function askDelete(skill) {
  pendingDelete.value = skill
  showDelete.value = true
}

async function confirmDelete() {
  if (!pendingDelete.value) return
  busy.value = true
  try {
    await deletePreset(pendingDelete.value)
    showDelete.value = false
    pendingDelete.value = null
    tray.updateMenu()
    await refresh()
  } catch {
    // 删除失败由父组件提示，保留确认框以便重试。
  } finally {
    busy.value = false
  }
}

onMounted(() => {
  refresh()
  store.loadLLMState().catch(() => app.showToast('读取模型列表失败', { tone: 'error' }))
})
onBeforeUnmount(() => app.closeModal('skillEditor'))
</script>

<style scoped>
.skill-head, .skill-filters, .skill-actions, .skill-name {
  display: flex;
  align-items: center;
  gap: var(--s-2);
}
.skill-head, .skill-filters, .hint { margin-bottom: var(--s-3); }
.skill-head h3 { margin: 0 auto 0 0; }
.skill-filters .ui-input { flex: 1; }
.skill-filters .ui-select { width: 112px; }
.skill { grid-template-columns: auto minmax(0, 1fr) auto; gap: var(--s-2); padding-inline: var(--s-3); }
.skill-name > :first-child, .excerpt { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.skill-name > :not(:first-child) { flex-shrink: 0; }
.skill-actions .toggle-switch { margin-left: var(--s-1); }
.star {
  width: 28px;
  height: 32px;
  background: transparent;
  color: var(--text-3);
  border: none;
  cursor: pointer;
  font-size: 19px;
}
.star:hover, .star[aria-pressed="true"] { color: var(--accent); }
@media (max-width: 980px) {
  .skill { grid-template-columns: auto minmax(0, 1fr); }
  .skill-actions { grid-column: 2; justify-content: flex-end; flex-wrap: wrap; }
  .skill-head { flex-wrap: wrap; }
}
</style>
