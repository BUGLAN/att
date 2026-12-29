<template>
  <button
    v-if="assistantEnabled"
    type="button"
    :class="compact ? 'ui-gbtn' : 'ui-tbtn is-gold'"
    :disabled="!items.length"
    aria-label="发送给助手"
    title="发送给助手"
    @click.stop="open"
  >
    <span :class="{ 'ui-tbtn-glyph': !compact }">{{ NAV_GLYPHS.assistant }}</span>
    <template v-if="!compact">发送给助手</template>
  </button>
  <Teleport v-if="visible" to="body">
    <dialog ref="dialog" aria-label="发送给助手" @close="visible = false">
      <header>
        <strong>发送给助手</strong>
        <button type="button" class="ui-tbtn" @click="dialog.close()">取消</button>
      </header>
      <p v-if="skipped" class="ui-meta">已跳过 {{ skipped }} 条{{ source === 'record' ? '没有文字的记录' : '非文本内容' }}</p>
      <div class="send-list">
        <section v-for="(options, i) in rows" :key="options[0].id">
          <div class="send-row">
            <span class="ui-meta">{{ materials[i].label }} · {{ textLength(materials[i].text) }} 字</span>
            <button
              v-if="options.length > 1"
              type="button"
              class="ui-tbtn is-line"
              @click="versions[i] = versions[i] ? 0 : 1"
            >{{ versions[i] ? '用优化稿' : '用原始稿' }}</button>
          </div>
          <p class="excerpt">{{ materials[i].text.slice(0, 500) }}</p>
        </section>
      </div>
      <p v-if="issue || error" role="alert">{{ issue || error }}</p>
      <footer>
        <BaseSelect v-model="skill" size="sm" aria-label="处理方式" :disabled="!skills.length || sending">
          <option value="">添加到新对话</option>
          <option v-for="item in skills" :key="item.id" :value="item.id">{{ item.name }}</option>
        </BaseSelect>
        <BaseButton
          variant="solid"
          size="sm"
          :loading="sending"
          :disabled="!ready || !!issue || !materials.length"
          @click="send"
        >{{ skill ? '立即运行' : '打开助手' }} · {{ materials.length }} 条</BaseButton>
      </footer>
    </dialog>
  </Teleport>
</template>

<script setup>
import { computed, nextTick, ref, shallowRef } from 'vue'
import { assistantEnabled, loadAssistantConfig } from '@/composables/useAssistantSettings'
import { useElectron } from '@/composables/useElectron'
import { NAV_GLYPHS } from '@/components/common/glyphs.mjs'
import BaseButton from '@/components/common/BaseButton.vue'
import BaseSelect from '@/components/common/BaseSelect.vue'
import { materialChoices, materialError, sourceSkills, textLength } from './materials.mjs'

const props = defineProps({
  source: { type: String, required: true },
  items: { type: Array, required: true },
  compact: Boolean
})
const emit = defineEmits(['sent'])
const dialog = ref(null)
const visible = ref(false)
const ready = ref(false)
const rows = shallowRef([])
const skipped = ref(0)
const versions = ref([])
const materials = computed(() => rows.value.map((options, i) => options[versions.value[i]]))
const issue = computed(() => materialError(materials.value))
const skills = shallowRef([])
const skill = ref('')
const sending = ref(false)
const error = ref('')

async function open() {
  // 锁定此次勾选的内容，后台更新或新复制的条目不能改变待发送的文本。
  rows.value = materialChoices(props.source, props.items)
  skipped.value = props.items.length - rows.value.length
  versions.value = rows.value.map(() => 0)
  skill.value = ''
  error.value = ''
  visible.value = true
  ready.value = false
  skills.value = []
  await nextTick()
  dialog.value?.showModal()
  const config = await loadAssistantConfig()
  if (!config?.settings.enabled) {
    error.value = config ? '请先启用落墨助手' : '读取助手设置失败，请重新打开'
    return
  }
  skills.value = sourceSkills(config.skills, props.source)
  ready.value = true
}

async function send() {
  if (sending.value || !ready.value || issue.value || !materials.value.length) return
  sending.value = true
  error.value = ''
  try {
    const { assistant } = useElectron()
    await assistant.open({
      source: props.source,
      materials: materials.value,
      skill_id: skill.value || undefined
    })
    dialog.value?.close()
    emit('sent')
  } catch {
    error.value = '打开落墨助手失败，请重试'
  } finally {
    sending.value = false
  }
}
</script>

<style scoped>
dialog {
  width: min(480px, 90vw);
  max-height: 80vh;
  margin: auto;
  padding: var(--s-4);
  border: 1px solid var(--line-strong);
  border-radius: var(--r-md);
  color: var(--text-1);
  background: var(--bg-card);
}
dialog[open] { display: flex; flex-direction: column; gap: var(--s-3); }
dialog::backdrop { background: var(--scrim-soft); }
header, footer, .send-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--s-2);
}
p { margin: 0; font-size: var(--fs-sm); }
p[role="alert"] { color: var(--warn); }
.send-list { overflow-y: auto; border-block: 1px solid var(--line-soft); }
section { padding: var(--s-2) 0; }
section + section { border-top: 1px solid var(--line-soft); }
.send-row { min-height: 30px; }
.excerpt {
  display: -webkit-box;
  height: 3.2em;
  line-height: 1.6;
  overflow: hidden;
  -webkit-box-orient: vertical;
  -webkit-line-clamp: 2;
  overflow-wrap: anywhere;
}
footer select { flex: 1; }
</style>
