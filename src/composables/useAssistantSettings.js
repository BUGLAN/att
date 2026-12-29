import { computed, onMounted, ref, shallowRef } from 'vue'
import { api } from '@/api/client'
import { useElectron } from '@/composables/useElectron'
import { useAppStore } from '@/stores/app'

// 助手与划词共用一份设置。切换分页时延续正在提交的请求，避免旧响应覆盖新设置。
const config = shallowRef(null)
const saving = ref(false)
const failed = ref(false)
const resetKey = ref(0)
let reading = null

export const assistantEnabled = computed(() => config.value?.settings.enabled === true)

export async function loadAssistantConfig() {
  if (saving.value) return config.value
  if (!reading) {
    failed.value = false
    reading = api.getAssistantConfig()
      .then((value) => {
        config.value = value
        return value
      })
      .catch(() => {
        failed.value = true
        return null
      })
      .finally(() => { reading = null })
  }
  return reading
}

export function useAssistantSettings() {
  const appStore = useAppStore()
  const { tray } = useElectron()
  const settings = computed(() => config.value?.settings)
  const skills = computed(() => config.value?.skills || [])

  async function save(patch) {
    if (saving.value || !settings.value) return
    saving.value = true
    try {
      if (reading && !(await reading)) return
      config.value = await api.updateAssistantSettings(patch)
      failed.value = false
      if ('enabled' in patch) tray.updateMenu()
    } catch (error) {
      // 失败时值未改变，Vue 不会自动恢复用户刚切换过的原生控件。
      resetKey.value++
      appStore.showToast(error?.message || '保存助手设置失败，请重试', { tone: 'error' })
    } finally {
      saving.value = false
    }
  }

  onMounted(loadAssistantConfig)
  return { settings, skills, saving, failed, resetKey, save, retry: loadAssistantConfig }
}
