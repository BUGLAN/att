<template>
  <div class="settings-stack">
    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">录音快捷键</h3>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">按住录音</span>
            <span class="setting-desc">按住说话，松开结束。</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="hotkeyDisplay"
              class="hotkey-input"
              :class="{ listening: isCapturingHotkey }"
              type="text"
              readonly
              aria-label="按住录音快捷键"
              placeholder="未设置 · 点击录入"
              data-hotkey-capture="hotkey"
              @click="startHotkeyCapture('hotkey')"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton v-if="hotkeyDisplay" variant="ghost" icon title="清空快捷键" aria-label="清空按住录音快捷键" @click="clearHotkey('hotkey')">
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M6 6l12 12M18 6L6 18" />
                </svg>
              </template>
            </BaseButton>
            <BaseButton variant="ghost" icon title="恢复默认快捷键" aria-label="恢复按住录音默认快捷键" @click="resetHotkey('hotkey')">
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M4 10.5A8 8 0 1 1 6.6 17" />
                  <path d="M4 5v5.5h5.5" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">点按录音</span>
            <span class="setting-desc">按一下开始，再按一下结束。</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="toggleHotkeyDisplay"
              class="hotkey-input"
              :class="{ listening: isCapturingToggleHotkey }"
              type="text"
              readonly
              aria-label="点按录音快捷键"
              placeholder="未设置 · 点击录入"
              data-hotkey-capture="record_toggle_hotkey"
              @click="startHotkeyCapture('record_toggle_hotkey')"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton
              v-if="toggleHotkeyDisplay"
              variant="ghost"
              icon
              title="清空快捷键"
              aria-label="清空点按录音快捷键"
              @click="clearHotkey('record_toggle_hotkey')"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M6 6l12 12M18 6L6 18" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
        <div v-if="!hotkeyDisplay && !toggleHotkeyDisplay" class="settings-note warn">
          <span>未设置录音快捷键，只能在首页点印章录音。</span>
        </div>
        <div v-if="status.error" class="settings-note warn">
          <span>{{ status.error }}</span>
          <BaseButton variant="outline" size="sm" @click="goSection('permissions')">查看权限</BaseButton>
        </div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">AI 助手</h3>
        <div v-for="row in assistantRows" :key="row.field" class="setting-item">
          <div class="setting-info">
            <span class="setting-label">{{ row.label }}</span>
            <span v-if="row.desc" class="setting-desc">{{ row.desc }}</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="hotkeyDisplayFor(form, row.field)"
              class="hotkey-input"
              :class="{ listening: captureTarget === row.field }"
              type="text"
              readonly
              :disabled="row.disabled"
              :aria-label="row.label + '快捷键'"
              placeholder="未设置 · 点击录入"
              :data-hotkey-capture="row.field"
              @click="startHotkeyCapture(row.field)"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton
              v-if="hotkeyDisplayFor(form, row.field)"
              variant="ghost"
              icon
              title="清空快捷键"
              :aria-label="'清空' + row.label + '快捷键'"
              @click="clearHotkey(row.field)"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M6 6l12 12M18 6L6 18" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
        <div v-if="!assistantEnabled" class="settings-note">启用 AI 助手后，以上快捷键才会生效。</div>
        <div v-if="skillsError" class="settings-note warn" role="alert">{{ skillsError }}</div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">窗口</h3>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">显示主窗口</span>
            <span class="setting-desc">按下时显示并聚焦主窗口；主窗口已在前台时隐藏。</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="showMainWindowHotkeyDisplay"
              class="hotkey-input"
              :class="{ listening: isCapturingShowMainWindowHotkey }"
              type="text"
              readonly
              aria-label="显示主窗口快捷键"
              placeholder="未设置 · 点击录入"
              data-hotkey-capture="show_main_window_hotkey"
              @click="startHotkeyCapture('show_main_window_hotkey')"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton
              v-if="showMainWindowHotkeyDisplay"
              variant="ghost"
              icon
              title="清空快捷键"
              aria-label="清空显示主窗口快捷键"
              @click="clearHotkey('show_main_window_hotkey')"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M6 6l12 12M18 6L6 18" />
                </svg>
              </template>
            </BaseButton>
            <BaseButton
              variant="ghost"
              icon
              title="恢复默认快捷键"
              aria-label="恢复显示主窗口默认快捷键"
              @click="resetHotkey('show_main_window_hotkey')"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M4 10.5A8 8 0 1 1 6.6 17" />
                  <path d="M4 5v5.5h5.5" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">优化选中文本</h3>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">启用</span>
            <span class="setting-desc">用 LLM 改写选中的文字。</span>
          </div>
          <label class="toggle-switch">
            <input v-model="form.rewrite_enabled" type="checkbox" aria-label="启用优化选中文本">
            <span class="toggle-slider"></span>
          </label>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">快捷键</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="rewriteHotkeyDisplay"
              class="hotkey-input"
              :class="{ listening: isCapturingRewriteHotkey }"
              type="text"
              readonly
              :disabled="!form.rewrite_enabled"
              aria-label="优化选中文本快捷键"
              placeholder="点击录入快捷键"
              data-hotkey-capture="rewrite_hotkey"
              @click="startHotkeyCapture('rewrite_hotkey')"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton
              variant="ghost"
              icon
              title="恢复默认快捷键"
              aria-label="恢复默认快捷键"
              :disabled="!form.rewrite_enabled"
              @click="resetHotkey('rewrite_hotkey')"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M4 10.5A8 8 0 1 1 6.6 17" />
                  <path d="M4 5v5.5h5.5" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">翻译选中文本</h3>
        <TranslateHotkeyItems />
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">语音改写选中文本</h3>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">按住快捷键说出改写要求</span>
            <span class="setting-desc">先选中文字，再按住快捷键说出「改得正式一点」「翻译成英文」等要求；松开后直接替换原选区。</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="voiceRewriteHotkeyDisplay"
              class="hotkey-input"
              :class="{ listening: isCapturingVoiceRewriteHotkey }"
              type="text"
              readonly
              aria-label="语音改写选中文本快捷键"
              placeholder="未设置 · 点击录入"
              data-hotkey-capture="voice_rewrite_hotkey"
              @click="startHotkeyCapture('voice_rewrite_hotkey')"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton
              v-if="voiceRewriteHotkeyDisplay"
              variant="ghost"
              icon
              title="清空快捷键"
              aria-label="清空语音改写选中文本快捷键"
              @click="clearHotkey('voice_rewrite_hotkey')"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M6 6l12 12M18 6L6 18" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
        <div v-if="!voiceRewriteHotkeyDisplay" class="settings-note">
          <span>默认未设置；录入组合键后启用。需要先在设置 → LLM 服务中配置模型。</span>
        </div>
      </div>
    </section>

    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">切换优化预设</h3>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">按一下切到下一个优化预设</span>
            <span class="setting-desc">按预设列表顺序循环切换录音后自动优化用的默认预设，悬浮窗会显示新预设名；录音中切换对这一段生效。托盘菜单「优化预设」里也能直接选。</span>
          </div>
          <div class="hotkey-input-wrapper">
            <BaseInput
              :value="cyclePresetHotkeyDisplay"
              class="hotkey-input"
              :class="{ listening: isCapturingCyclePresetHotkey }"
              type="text"
              readonly
              aria-label="切换优化预设快捷键"
              placeholder="未设置 · 点击录入"
              data-hotkey-capture="cycle_preset_hotkey"
              @click="startHotkeyCapture('cycle_preset_hotkey')"
              @blur="stopHotkeyCapture()"
            />
            <BaseButton
              v-if="cyclePresetHotkeyDisplay"
              variant="ghost"
              icon
              title="清空快捷键"
              aria-label="清空切换优化预设快捷键"
              @click="clearHotkey('cycle_preset_hotkey')"
            >
              <template #icon>
                <svg viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <path d="M6 6l12 12M18 6L6 18" />
                </svg>
              </template>
            </BaseButton>
          </div>
        </div>
        <div v-if="!cyclePresetHotkeyDisplay" class="settings-note">
          <span>默认未设置；录入组合键后启用。</span>
        </div>
      </div>
    </section>

    <div v-if="hotkeyError" class="settings-note warn">
      <span>{{ hotkeyError }}</span>
    </div>
  </div>
</template>

<script setup>
import { computed, inject, onMounted, ref } from 'vue'
import { api } from '@/api/client'
import { hotkeyDisplayFor, skillHotkeyField } from '../settingsHotkeys.mjs'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseInput from '@/components/common/BaseInput.vue'
import { useElectron } from '@/composables/useElectron'
import TranslateHotkeyItems from '../TranslateHotkeyItems.vue'
import { SETTINGS_CTX } from '../settingsContext.js'

const {
  form,
  hotkeyDisplay,
  isCapturingHotkey,
  toggleHotkeyDisplay,
  isCapturingToggleHotkey,
  showMainWindowHotkeyDisplay,
  isCapturingShowMainWindowHotkey,
  rewriteHotkeyDisplay,
  isCapturingRewriteHotkey,
  voiceRewriteHotkeyDisplay,
  isCapturingVoiceRewriteHotkey,
  cyclePresetHotkeyDisplay,
  isCapturingCyclePresetHotkey,
  hotkeyError,
  hotkeySkills,
  captureTarget,
  startHotkeyCapture,
  stopHotkeyCapture,
  resetHotkey,
  clearHotkey,
  goSection
} = inject(SETTINGS_CTX)
const { getHotkeyStatus } = useElectron()
const status = ref({ enabled: true, error: null })

const assistantEnabled = ref(true)
const skillsError = ref('')
const assistantRows = computed(() => {
  const rows = [
    { field: 'assistant_open_hotkey', label: '唤起助手', desc: '选中文字后按下，或直接唤起助手。' },
    { field: 'assistant_voice_hotkey', label: '助手语音指令', desc: '按住说出要求，松开执行。按 Esc 取消。' }
  ]
  for (const skill of hotkeySkills.value) {
    rows.push({
      field: skillHotkeyField(skill.id),
      label: '技能 · ' + skill.name,
      desc: skill.enabled ? '' : '技能已停用',
      disabled: !skill.enabled
    })
  }
  return rows
})

onMounted(async () => {
  try {
    const config = await api.getAssistantConfig()
    hotkeySkills.value = config.skills
    assistantEnabled.value = config.settings.enabled
  } catch {
    skillsError.value = '无法读取助手技能，重新进入快捷键页可重试。'
  }
})

onMounted(async () => {
  try {
    status.value = (await getHotkeyStatus()) || status.value
  } catch (error) {
    console.warn('[Settings] 读取快捷键状态失败：', error)
  }
})
</script>
