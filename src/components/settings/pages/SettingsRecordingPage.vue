<template>
  <div class="settings-stack">
    <!-- 录音模式已移到「识别引擎」页：流式是否可用取决于引擎，两者放在一起选 -->
    <section class="settings-section">
      <div class="settings-group">
        <h3 class="settings-group-title">输入设备</h3>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">麦克风</span>
          </div>
          <BaseSelect v-model="form.audio_input_device">
            <option value="default">系统默认</option>
            <option v-for="device in audioInputDevices" :key="device.deviceId" :value="device.deviceId">
              {{ device.label || `麦克风 ${device.deviceId.slice(0, 8)}` }}
            </option>
          </BaseSelect>
        </div>
        <div class="setting-item">
          <div class="setting-info">
            <span class="setting-label">录音时暂停其他音频</span>
            <span class="setting-desc">结束后自动恢复。</span>
          </div>
          <label class="toggle-switch">
            <input v-model="form.pause_audio_on_recording" type="checkbox" aria-label="录音时暂停其他音频">
            <span class="toggle-slider"></span>
          </label>
        </div>
      </div>

      <div class="settings-group">
        <h3 class="settings-group-title">鼠标手势</h3>
        <div class="setting-item" title="左右摇动鼠标，在鼠标处出现录音图标：点一下开始，再点一下结束">
          <div class="setting-info">
            <span class="setting-label">摇动鼠标唤出录音</span>
          </div>
          <label class="toggle-switch">
            <input v-model="form.mouse_shake_enabled" type="checkbox" aria-label="摇动鼠标唤出录音">
            <span class="toggle-slider"></span>
          </label>
        </div>
        <div v-if="form.mouse_shake_enabled" class="setting-item" title="左右摇几个来回才唤出：越少越灵敏，也越容易误触">
          <div class="setting-info">
            <span class="setting-label">摇动阈值</span>
          </div>
          <BaseSelect v-model.number="form.mouse_shake_rounds" aria-label="摇动阈值">
            <option v-for="rounds in shakeRoundOptions" :key="rounds" :value="rounds">{{ rounds }} 个来回</option>
          </BaseSelect>
        </div>
        <div v-if="form.mouse_shake_enabled" class="setting-item" title="图标出现后，这么久没点就自动消失">
          <div class="setting-info">
            <span class="setting-label">不点击自动消失</span>
          </div>
          <BaseSelect v-model.number="form.mouse_shake_hold_seconds" aria-label="不点击自动消失">
            <option v-for="seconds in shakeHoldOptions" :key="seconds" :value="seconds">{{ seconds }} 秒</option>
          </BaseSelect>
        </div>
      </div>
    </section>
  </div>
</template>

<script setup>
import { computed, inject } from 'vue'
import BaseSelect from '@/components/common/BaseSelect.vue'
import { SETTINGS_CTX } from '../settingsContext.js'
import { MOUSE_SHAKE_HOLD_SECONDS, MOUSE_SHAKE_ROUNDS, optionsWithCurrent } from '../mouseShake.mjs'

const { form, audioInputDevices } = inject(SETTINGS_CTX)
const shakeRoundOptions = computed(() => optionsWithCurrent(MOUSE_SHAKE_ROUNDS, form.value.mouse_shake_rounds))
const shakeHoldOptions = computed(() => optionsWithCurrent(MOUSE_SHAKE_HOLD_SECONDS, form.value.mouse_shake_hold_seconds))
</script>
