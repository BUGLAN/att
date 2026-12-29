<template>
  <!-- 「翻译选中文本」的开关与快捷键：快捷键页和划词翻译页各放一份，写的是同一组表单字段 -->
  <div class="setting-item">
    <div class="setting-info">
      <span class="setting-label">快捷键翻译</span>
      <span class="setting-desc">选中文字后按一下翻译，再按一下收起。</span>
    </div>
    <label class="toggle-switch">
      <input v-model="form.translate_enabled" type="checkbox" aria-label="启用快捷键翻译">
      <span class="toggle-slider"></span>
    </label>
  </div>
  <div class="setting-item">
    <div class="setting-info">
      <span class="setting-label">快捷键</span>
    </div>
    <div class="hotkey-input-wrapper">
      <BaseInput
        :value="translateHotkeyDisplay"
        class="hotkey-input"
        :class="{ listening: isCapturingTranslateHotkey }"
        type="text"
        readonly
        :disabled="!form.translate_enabled"
        aria-label="翻译选中文本快捷键"
        placeholder="点击录入快捷键"
        data-hotkey-capture="translate_hotkey"
        @click="startHotkeyCapture('translate_hotkey')"
        @blur="stopHotkeyCapture()"
      />
      <BaseButton
        variant="ghost"
        icon
        title="恢复默认快捷键"
        aria-label="恢复翻译选中文本默认快捷键"
        :disabled="!form.translate_enabled"
        @click="resetHotkey('translate_hotkey')"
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
</template>

<script setup>
import { inject } from 'vue'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseInput from '@/components/common/BaseInput.vue'
import { SETTINGS_CTX } from './settingsContext.js'

const {
  form,
  translateHotkeyDisplay,
  isCapturingTranslateHotkey,
  startHotkeyCapture,
  stopHotkeyCapture,
  resetHotkey
} = inject(SETTINGS_CTX)
</script>
