<template>
  <div class="settings-stack">
    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">选中文字后</h3>
        <div v-if="failed" class="settings-note warn" role="alert">
          <span>读取划词设置失败</span>
          <BaseButton size="sm" @click="retry">重试</BaseButton>
        </div>
        <template v-else-if="settings" :key="resetKey">
          <div class="setting-item">
            <div class="setting-info">
              <span class="setting-label">划词入口</span>
              <span class="setting-desc">点击图标或技能才会发送选中文字。</span>
            </div>
            <BaseSelect
              :model-value="settings.icon_mode"
              :disabled="saving"
              aria-label="划词入口"
              @update:model-value="setMode"
            >
              <option value="off">关闭</option>
              <option value="single">单图标</option>
              <option value="toolbar" :disabled="!settings.enabled">技能工具栏</option>
            </BaseSelect>
          </div>
          <div v-if="!settings.enabled" class="settings-note">
            <span>助手已关闭，单图标仅可用于翻译。</span>
            <BaseButton size="sm" @click="goSection('assistant')">助手设置</BaseButton>
          </div>
          <div v-if="settings.icon_mode === 'single'" class="setting-item">
            <div class="setting-info"><span class="setting-label">默认技能</span></div>
            <BaseSelect
              :model-value="settings.icon_skill"
              :disabled="saving"
              aria-label="单图标默认技能"
              @update:model-value="save({ icon_skill: $event })"
            >
              <option v-if="!skillName(settings.icon_skill)" :value="settings.icon_skill" disabled>原技能不可用</option>
              <option v-for="item in choices" :key="item.id" :value="item.id" :disabled="!settings.enabled && item.id !== 'translate'">
                {{ item.name }}
              </option>
            </BaseSelect>
          </div>
          <template v-if="settings.icon_mode === 'toolbar'">
            <div class="setting-item">
              <div class="setting-info">
                <span class="setting-label">常用技能 · {{ settings.toolbar.length }} / 4</span>
                <span class="setting-desc">按下方顺序从左到右排列。</span>
              </div>
              <BaseSelect
                :key="settings.toolbar.join(',')"
                model-value=""
                aria-label="添加常用技能"
                :disabled="saving || !remaining.length || settings.toolbar.length >= 4"
                @update:model-value="addSkill"
              >
                <option value="" disabled>{{ settings.toolbar.length >= 4 ? '已满 4 个' : '添加技能' }}</option>
                <option v-for="item in remaining" :key="item.id" :value="item.id">{{ item.name }}</option>
              </BaseSelect>
            </div>
            <div v-for="(id, index) in settings.toolbar" :key="id" class="setting-item">
              <div class="setting-info">
                <span class="setting-label">{{ index + 1 }} · {{ skillName(id) || '原技能不可用' }}</span>
              </div>
              <div class="setting-actions-inline">
                <BaseButton size="sm" :disabled="saving || !index" :aria-label="`上移 ${skillName(id)}`" @click="moveSkill(index, -1)">上移</BaseButton>
                <BaseButton size="sm" :disabled="saving || index + 1 === settings.toolbar.length" :aria-label="`下移 ${skillName(id)}`" @click="moveSkill(index, 1)">下移</BaseButton>
                <BaseButton size="sm" variant="ghost" :disabled="saving || settings.toolbar.length === 1" :aria-label="`移除 ${skillName(id)}`" @click="save({ toolbar: settings.toolbar.filter(item => item !== id) })">移除</BaseButton>
              </div>
            </div>
          </template>
          <div v-if="settings.icon_mode !== 'off'" class="settings-note">
            <span>可选用支持「选中文本」的技能。</span>
            <BaseButton size="sm" @click="goSection('presets')">自定义技能</BaseButton>
          </div>
          <div class="setting-item">
            <div class="setting-info">
              <span class="setting-label">取词方式</span>
              <span v-if="smart" class="setting-desc">系统读不到选中文字时，点击划词入口或按快捷键才会尝试复制并还原剪贴板，或提示你手动复制。</span>
              <span v-else class="setting-desc">只通过系统接口读取选中文字，不使用剪贴板。</span>
            </div>
            <BaseSelect
              :model-value="settings.selection_mode"
              :disabled="saving"
              aria-label="取词方式"
              @update:model-value="save({ selection_mode: $event })"
            >
              <option value="standard">标准取词</option>
              <option value="smart">智能取词</option>
            </BaseSelect>
          </div>
          <div class="setting-item auto-copy">
            <div class="setting-info">
              <span class="setting-label">识别选中自动复制</span>
              <span class="setting-desc">{{ smart ? '如果应用在选中时自动复制，落墨可从剪贴板读取这次选中的文字。' : '仅智能取词可用。' }}</span>
            </div>
            <label class="toggle-switch">
              <input
                type="checkbox"
                aria-label="识别选中自动复制"
                :checked="smart && settings.detect_auto_copy"
                :disabled="saving || !smart"
                @change="save({ detect_auto_copy: $event.target.checked })"
              >
              <span class="toggle-slider"></span>
            </label>
          </div>
        </template>
        <span v-else class="ui-meta">正在读取划词设置…</span>
        <div v-if="needsAccessibility" class="settings-note warn">
          <span>读取选中文字需要「辅助功能」权限，授权后请重启落墨。</span>
          <BaseButton variant="outline" size="sm" @click="goSection('permissions')">查看权限</BaseButton>
        </div>
      </div>
    </section>

    <section v-if="settings ? settings.icon_mode !== 'off' : form.translate_icon_enabled" class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">不显示图标的应用</h3>
        <div v-for="app in form.translate_excluded_apps" :key="app.id" class="setting-item">
          <div class="setting-info">
            <span class="setting-label">{{ app.name }}</span>
            <span v-if="app.id !== app.name" class="setting-desc ui-mono">{{ app.id }}</span>
          </div>
          <div class="setting-actions-inline">
            <BaseButton variant="ghost" size="sm" :aria-label="`移除 ${app.name}`" @click="removeApp(app.id)">移除</BaseButton>
          </div>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">添加应用</span>
            <span class="setting-desc">这些应用里仍可用快捷键翻译。</span>
          </div>
          <BaseSelect
            :key="pickerKey"
            model-value=""
            aria-label="添加不显示图标的应用"
            @focus="loadApps"
            @update:model-value="addApp"
          >
            <option value="">{{ appChoices.length ? '选择正在运行的应用' : '没有可添加的应用' }}</option>
            <option v-for="app in appChoices" :key="app.id" :value="app.id">{{ app.name }}</option>
          </BaseSelect>
        </div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">翻译</h3>
        <TranslateHotkeyItems />
        <div v-if="hotkeyError" class="settings-note warn">
          <span>{{ hotkeyError }}</span>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">翻译模型</span>
          </div>
          <BaseSelect v-model="form.translate_model_id" :disabled="!models.length" aria-label="翻译模型">
            <option value="">{{ defaultModelText }}</option>
            <option v-for="model in models" :key="model.id" :value="model.id">{{ modelLabel(model) }}</option>
            <option v-if="isModelMissing" :value="form.translate_model_id">已删除的模型</option>
          </BaseSelect>
        </div>
        <div v-if="llmLoaded && !models.length" class="settings-note warn">
          <span>请先配置 LLM 服务。</span>
          <BaseButton variant="outline" size="sm" @click="goSection('llm')">去配置</BaseButton>
        </div>
        <div v-else-if="isModelMissing" class="settings-note warn">
          <span>选定的翻译模型已被删除，请重新选择。</span>
        </div>
        <div v-else-if="destination" class="settings-note">
          <span v-if="destination.local">本地模型，选中的文字和追问不离开本机。</span>
          <span v-else>选中的文字和追问会发给 {{ destination.name }}<template v-if="destination.host">（{{ destination.host }}）</template>，翻译记录不保存。</span>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">默认模式</span>
            <span class="setting-desc">{{ form.translate_mode === 'quick' ? '只给译文。' : '译文之后再讲解词义、用法和关键概念。' }}</span>
          </div>
          <BaseSelect v-model="form.translate_mode" aria-label="默认模式">
            <option v-for="mode in LEARN_FIRST_MODES" :key="mode.value" :value="mode.value">{{ mode.label }}</option>
          </BaseSelect>
        </div>
        <div class="setting-item">
          <div class="setting-info"><span class="setting-label">源语言</span></div>
          <BaseSelect v-model="form.translate_source_lang" aria-label="源语言">
            <option :value="AUTO_SOURCE.code">{{ AUTO_SOURCE.label }}</option>
            <option v-for="language in LANGUAGES" :key="language.code" :value="language.code">{{ language.label }}</option>
          </BaseSelect>
        </div>
        <div class="setting-item">
          <div class="setting-info"><span class="setting-label">目标语言</span></div>
          <BaseSelect v-model="form.translate_target_lang" aria-label="目标语言">
            <option v-for="language in LANGUAGES" :key="language.code" :value="language.code">{{ language.label }}</option>
          </BaseSelect>
        </div>
        <div class="setting-item">
          <div class="setting-info"><span class="setting-label">解读语言</span></div>
          <BaseSelect v-model="form.translate_explain_lang" aria-label="解读语言">
            <option v-for="language in LANGUAGES" :key="language.code" :value="language.code">{{ language.label }}</option>
          </BaseSelect>
        </div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">翻译悬浮窗</h3>
        <div class="setting-item">
          <div class="setting-info"><span class="setting-label">尺寸</span></div>
          <div class="setting-actions-inline">
            <span class="ui-meta ui-mono">{{ layout.width }} × {{ layout.height }}</span>
            <BaseButton variant="outline" size="sm" :disabled="isDefaultSize" @click="resetSize">恢复默认</BaseButton>
          </div>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">位置</span>
          </div>
          <div class="setting-actions-inline">
            <span class="ui-meta">{{ layout.moved ? '已拖离选区' : '跟随选区' }}</span>
            <BaseButton
              variant="outline"
              size="sm"
              :disabled="!layout.moved"
              :title="layout.moved ? '把悬浮窗移回选区旁边' : '悬浮窗每次都在选区旁边打开'"
              @click="resetPosition"
            >恢复默认</BaseButton>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>

<script setup>
import { computed, inject, onBeforeUnmount, onMounted, ref } from 'vue'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseSelect from '@/components/common/BaseSelect.vue'
import { AUTO_SOURCE, LANGUAGES, MODES } from '@/components/translate/languages.mjs'
import { effectiveModel, modelDestination, modelLabel } from '@/components/translate/modelDestination.mjs'
import { sourceSkills, moveToolbarSkill } from '@/components/assistant/materials.mjs'
import { useAssistantSettings } from '@/composables/useAssistantSettings'
import { useElectron } from '@/composables/useElectron'
import { useAppStore } from '@/stores/app'
import { useSettingsStore } from '@/stores/settings'
import TranslateHotkeyItems from '../TranslateHotkeyItems.vue'
import { SETTINGS_CTX } from '../settingsContext.js'

/** 下拉里把默认的「学习解读」放前面 */
const LEARN_FIRST_MODES = [...MODES].reverse()

const { form, hotkeyError, goSection } = inject(SETTINGS_CTX)
const { translatePanel, listRunningApps, getPermissionStatus } = useElectron()
const appStore = useAppStore()
const settingsStore = useSettingsStore()

const { settings, skills, saving, failed, resetKey, save, retry } = useAssistantSettings()
const smart = computed(() => settings.value?.selection_mode === 'smart')
const choices = computed(() => sourceSkills(skills.value, 'selection'))
const remaining = computed(() => choices.value.filter((skill) => !settings.value.toolbar.includes(skill.id)))

function skillName(id) {
  return choices.value.find((skill) => skill.id === id)?.name
}

function setMode(icon_mode) {
  const patch = { icon_mode }
  if (icon_mode === 'single' && (!settings.value.enabled || !skillName(settings.value.icon_skill))) {
    patch.icon_skill = 'translate'
  }
  if (icon_mode === 'toolbar' && !settings.value.toolbar.length) {
    patch.toolbar = choices.value.slice(0, 4).map((skill) => skill.id)
  }
  return save(patch)
}

function addSkill(id) {
  if (settings.value.toolbar.length >= 4 || !remaining.value.some((skill) => skill.id === id)) return
  return save({ toolbar: [...settings.value.toolbar, id] })
}

function moveSkill(index, delta) {
  return save({ toolbar: moveToolbarSkill(settings.value.toolbar, index, delta) })
}

// ---- 模型与发送对象 ----
// 加载完成前不下结论，避免「请先配置」一闪而过
const llmLoaded = ref(false)
const models = computed(() => settingsStore.llmModels)
const isModelMissing = computed(() => (
  llmLoaded.value && Boolean(form.value.translate_model_id) &&
  !models.value.some((model) => model.id === form.value.translate_model_id)
))
const defaultModelText = computed(() => {
  const model = effectiveModel(models.value, '', settingsStore.llmDefaultModelId)
  return model ? `跟随默认模型（${modelLabel(model)}）` : '跟随默认模型'
})
const destination = computed(() => {
  const model = effectiveModel(models.value, form.value.translate_model_id, settingsStore.llmDefaultModelId)
  const profile = settingsStore.llmProfiles.find((item) => item.id === model?.profile_id)
  return modelDestination(profile, settingsStore.llmProviders)
})

// ---- 排除的应用 ----
const runningApps = ref([])
const pickerKey = ref(0)
const appChoices = computed(() => {
  const excluded = new Set(form.value.translate_excluded_apps.map((app) => app.id.toLowerCase()))
  return runningApps.value.filter((app) => !excluded.has(app.id.toLowerCase()))
})

async function loadApps() {
  try {
    runningApps.value = (await listRunningApps()) || []
  } catch (error) {
    appStore.showToast(`读取正在运行的应用失败：${error?.message || error}`, { tone: 'error' })
  }
}

function addApp(id) {
  const app = runningApps.value.find((item) => item.id === id)
  if (app) {
    form.value.translate_excluded_apps = [...form.value.translate_excluded_apps, { id: app.id, name: app.name }]
  }
  // 选完回到占位项
  pickerKey.value += 1
}

function removeApp(id) {
  form.value.translate_excluded_apps = form.value.translate_excluded_apps.filter((app) => app.id !== id)
}

// ---- 悬浮窗尺寸与位置：由拖动写入，不在设置表单里；回到本窗口时刷新 ----
const layout = ref({ width: 460, height: 420, default_width: 460, default_height: 420, moved: false })
const isDefaultSize = computed(() => (
  layout.value.width === layout.value.default_width && layout.value.height === layout.value.default_height
))

async function loadLayout() {
  try {
    layout.value = (await translatePanel.getLayout()) || layout.value
  } catch (error) {
    console.warn('[Settings] 读取翻译悬浮窗布局失败：', error)
  }
}

async function resetSize() {
  await translatePanel.resetSize()
  await loadLayout()
}

async function resetPosition() {
  await translatePanel.resetPosition()
  await loadLayout()
}

// ---- 权限 ----
const needsAccessibility = ref(false)
async function loadPermission() {
  try {
    const status = await getPermissionStatus()
    needsAccessibility.value = status?.items?.some((item) => item.id === 'accessibility' && item.state === 'denied') || false
  } catch (error) {
    console.warn('[Settings] 读取权限状态失败：', error)
  }
}

function refresh() {
  void loadLayout()
  void loadPermission()
}

onMounted(() => {
  refresh()
  void loadApps()
  settingsStore.loadLLMState().catch(() => {}).finally(() => {
    llmLoaded.value = true
  })
  settingsStore.loadLLMProviders?.().catch(() => {})
  window.addEventListener('focus', refresh)
})

onBeforeUnmount(() => window.removeEventListener('focus', refresh))
</script>

<style scoped>
.auto-copy {
  grid-template-columns: minmax(0, 1fr) auto;
}

.auto-copy input:disabled + .toggle-slider {
  opacity: 0.55;
  cursor: not-allowed;
}
</style>
