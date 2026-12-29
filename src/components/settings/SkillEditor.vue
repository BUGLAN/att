<template>
  <Modal class="skill-editor" :title="title" modal-name="skillEditor" :close-on-backdrop="false">
    <div class="tabs" role="group" aria-label="技能设置">
      <BaseButton
        v-for="label in tabs" :key="label" size="sm" variant="ghost"
        :active="tab === label" :aria-pressed="tab === label" @click="tab = label"
      >{{ label }}</BaseButton>
    </div>
    <fieldset :disabled="saving || testing">
      <div v-show="tab === '内容'" class="fields">
        <div class="name-fields"><label>名称
          <BaseInput v-model="draft.name" :readonly="draft.is_builtin" :maxlength="MAX_NAME_CHARS" placeholder="例如 周报整理" />
        </label>
        <label>图标
          <BaseInput v-model="draft.icon" :readonly="draft.id === 'translate'" :placeholder="draft.id === 'translate' ? '譯' : '首字'" />
        </label></div>
        <label>描述
          <BaseInput v-model="draft.description" placeholder="简述这个技能能做什么、适合何时使用" />
        </label>
        <label>提示词
          <BaseTextarea v-model="draft.prompt" :rows="8" :readonly="draft.is_builtin" placeholder="写给模型的处理规则，输入文本会自动附上。" />
        </label>
        <p class="setting-desc">{{ draft.is_builtin ? '内置名称和提示词只读，复制为自定义技能后可改写。' : '勾选「录音」后可作为录音优化预设。' }}</p>
      </div>
      <div v-show="tab === '调用设置'" class="fields">
        <div class="columns">
          <label>专属模型
            <BaseSelect v-model="draft.model_id">
              <option value="">{{ draft.id === 'translate' ? '跟随默认模型' : '跟随默认设置' }}</option>
              <option v-for="model in store.llmModels" :key="model.id" :value="model.id">{{ modelLabel(model) }}</option>
              <option v-if="missingModel" :value="draft.model_id">已删除的模型</option>
            </BaseSelect>
          </label>
          <label>输出方式
            <BaseSelect v-model="draft.output" :disabled="draft.id === 'translate'" :title="draft.id === 'translate' ? '翻译始终在悬浮窗中阅读' : ''">
              <option v-for="(label, key) in OUTPUT_LABELS" :key="key" :value="key">{{ label }}</option>
            </BaseSelect>
          </label>
        </div>
        <p v-if="draft.id === 'translate'" class="setting-desc">与划词翻译共用模型。语言和学习模式请在划词翻译中调整。</p>
        <div>
          <p>助手输入来源</p>
          <div class="choices">
            <label v-for="(label, key) in inputLabels" :key="key">
              <input v-model="draft.inputs" type="checkbox" :value="key">{{ label }}
            </label>
          </div>
        </div>
        <label>关键词
          <BaseInput v-model="draft.keywordText" placeholder="用逗号分隔，例如 周报，工作总结" />
        </label>
        <div class="choices">
          <label><input v-model="draft.agent" type="checkbox">允许 Agent 自动调用</label>
        </div>
        <p class="setting-desc">助手按输入来源筛选技能，仍遵守剪贴板和转写记录的访问设置。</p>
      </div>
      <div v-show="tab === '测试'" class="fields">
        <label>测试文本
          <BaseTextarea v-model="sample" :rows="4" placeholder="输入一段示例，试试当前提示词。" />
        </label>
        <p class="setting-desc">测试会把示例和当前提示词发送给所选模型。结果只在这里预览。</p>
      </div>
    </fieldset>
    <div v-show="tab === '测试'" class="fields test">
      <div>
        <BaseButton v-if="testing" size="sm" @click="stop">停止测试</BaseButton>
        <BaseButton v-else size="sm" :disabled="!sample.trim() || !draft.prompt.trim() || saving" @click="runTest">开始测试</BaseButton>
      </div>
      <BaseTextarea :model-value="result" :rows="6" readonly aria-label="测试结果" :placeholder="testing ? '正在生成…' : '测试结果'" />
    </div>
    <template #footer>
      <p v-if="error" role="alert">{{ error }}</p>
      <BaseButton v-if="draft.id" :disabled="saving || testing" variant="ghost" @click="copyDraft">复制为新技能</BaseButton>
      <span class="spacer"></span>
      <BaseButton variant="outline" :disabled="saving" @click="close">取消</BaseButton>
      <BaseButton variant="solid" :loading="saving" :disabled="testing" @click="save">保存</BaseButton>
    </template>
  </Modal>
</template>

<script setup>
import { computed, onBeforeUnmount, ref, watch } from 'vue'
import { api } from '@/api/client'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseInput from '@/components/common/BaseInput.vue'
import BaseSelect from '@/components/common/BaseSelect.vue'
import BaseTextarea from '@/components/common/BaseTextarea.vue'
import Modal from '@/components/common/Modal.vue'
import { modelLabel } from '@/components/translate/modelDestination.mjs'
import { useAppStore } from '@/stores/app'
import { useSettingsStore } from '@/stores/settings'
import { MAX_NAME_CHARS } from './presetLogic.mjs'
import { createSkillDraft, INPUT_LABELS, OUTPUT_LABELS, skillPatch, testSkill, validateSkill } from './skillLogic.mjs'

const props = defineProps({ skill: Object, skills: { type: Array, required: true } })
const emit = defineEmits(['saved'])
const app = useAppStore()
const store = useSettingsStore()
const tabs = ['内容', '调用设置', '测试']
const tab = ref(tabs[0])
const draft = ref(createSkillDraft(props.skill, props.skills))
const inputLabels = computed(() => draft.value.is_builtin && !draft.value.is_preset
  ? Object.fromEntries(Object.entries(INPUT_LABELS).filter(([key]) => key !== 'recording'))
  : INPUT_LABELS)
const title = computed(() => !draft.value.id ? '新增技能' : draft.value.is_builtin ? '内置技能' : '编辑技能')
const missingModel = computed(() => draft.value.model_id && !store.llmModels.some(m => m.id === draft.value.model_id))
const saving = ref(false)
const error = ref('')
const sample = ref('')
const result = ref('')
const testing = ref(false)
let request
let saved = props.skill

watch([draft, sample], () => {
  error.value = ''
  result.value = ''
}, { deep: true })

function close() {
  app.closeModal('skillEditor')
}

function copyDraft() {
  draft.value = createSkillDraft(draft.value, props.skills, true)
  saved = undefined
  error.value = ''
  tab.value = '内容'
}

function stop() {
  request?.abort()
  testing.value = false
}

onBeforeUnmount(stop)

async function runTest() {
  request = new AbortController()
  const { signal } = request
  testing.value = true
  error.value = ''
  result.value = ''
  try {
    await testSkill(api.streamAssistant, draft.value, sample.value, signal, delta => { result.value += delta })
  } catch (e) {
    if (!signal.aborted) error.value = e.message || '测试失败'
  } finally {
    if (!signal.aborted) testing.value = false
  }
}

async function save() {
  const item = draft.value
  error.value = validateSkill(item, props.skills)
  if (error.value) {
    tab.value = item.inputs.length && !error.value.includes('关键词') ? '内容' : '调用设置'
    return
  }
  saving.value = true
  let presetWritten = false
  try {
    if (!item.is_builtin) {
      const payload = { name: item.name.trim(), prompt_template: item.prompt.trim() }
      if (!item.id) {
        // 新建成功即记住 ID，后续选项保存失败时可以原地重试。
        item.id = (await api.createPreset(payload)).id
        presetWritten = true
      } else if (item.name !== saved?.name || item.prompt !== saved?.prompt) {
        await api.updatePreset(item.id, payload)
        presetWritten = true
      }
    }
    const patch = skillPatch(item, saved)
    if (Object.keys(patch).length) {
      const response = await api.saveSettings({ skills: { [item.id]: patch } })
      if (item.id === 'translate' && 'model_id' in patch) {
        store.settings.translate_model_id = response.translate_model_id || ''
      }
    }
    emit('saved', presetWritten)
    app.showToast(`已保存技能「${item.name}」`, { tone: 'success' })
    close()
  } catch (e) {
    if (presetWritten) emit('saved', true)
    error.value = (presetWritten ? '提示词已保存，调用设置未保存。' : '') + (e.message || '保存失败')
  } finally {
    saving.value = false
  }
}
</script>

<style scoped>
.skill-editor :deep(.modal-content) {
  max-width: 580px;
  height: 620px;
}
.skill-editor :deep(.modal-footer) { flex-wrap: wrap; align-items: center; }
.tabs, .choices, .choices label { display: flex; align-items: center; gap: var(--s-2); }
.tabs { margin-bottom: var(--s-4); }
fieldset { min-width: 0; padding: 0; border: 0; margin: 0; }
.fields { display: grid; gap: var(--s-4); font-size: var(--fs-sm); color: var(--text-2); }
.fields label { display: grid; min-width: 0; gap: var(--s-2); }
.fields textarea { resize: none; }
.name-fields { display: grid; grid-template-columns: 1fr 84px; gap: var(--s-3); }
.columns { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: var(--s-3); }
.choices { flex-wrap: wrap; gap: var(--s-3); margin-top: var(--s-2); }
.choices label { display: flex; cursor: pointer; }
.choices input { accent-color: var(--accent); }
.test { margin-top: var(--s-3); }
.spacer { flex: 1; }
[role="alert"] { flex-basis: 100%; color: var(--err); font-size: var(--fs-sm); overflow-wrap: anywhere; }
</style>
