import { MAX_NAME_CHARS, validatePresetDraft } from './presetLogic.mjs'

export const INPUT_LABELS = {
  selection: '选中文字', recording: '录音', clipboard: '剪贴板', record: '转写记录', session: '助手会话'
}
export const OUTPUT_LABELS = {
  preview: '预览', replace: '替换选区', copy: '复制', insert: '插入光标处', chat: '在会话中显示'
}

function emptySkill() {
  return {
    id: '', name: '', icon: '', prompt: '', description: '', keywords: [], agent: false,
    inputs: Object.keys(INPUT_LABELS), output: 'preview', model_id: '', is_builtin: false
  }
}

// 复制不继承启用状态、自动调用授权、常用和排序，副本与原技能各自管理。
export function createSkillDraft(skill, skills, copy = false) {
  const source = skill || emptySkill()
  const draft = {
    ...source, model_id: source.model_id || '', inputs: [...source.inputs],
    keywordText: source.keywordText ?? source.keywords.join('，')
  }
  if (!copy) return draft
  const names = new Set(skills.map(item => item.name))
  for (let i = 1; ; i++) {
    const suffix = i === 1 ? ' 副本' : ` 副本 ${i}`
    const name = Array.from(source.name).slice(0, MAX_NAME_CHARS - suffix.length).join('') + suffix
    if (!names.has(name)) {
      return { ...draft, name, keywordText: '', keywords: [], id: '', is_builtin: false, is_preset: true, agent: false, enabled: true, favorite: false, order: 0 }
    }
  }
}

export function validateSkill(draft, skills) {
  if (!draft.inputs.length) return '请至少选择一种输入来源'
  if (Array.from((draft.icon || '').trim()).length > 1) return '图标请填写一个字或一个符号'
  const keys = draft.keywordText.split(/[,，;；、\n]/).map(word => word.trim().toLowerCase()).filter(Boolean)
  const conflict = skills.find(skill => skill.id !== draft.id && skill.enabled &&
    [skill.name, ...skill.keywords].some(word => keys.includes(word.trim().toLowerCase())))
  if (conflict) return '关键词已用于「' + conflict.name + '」，请更换'
  if (draft.is_builtin) return ''
  const existing = skills.find(skill => skill.id === draft.id)
  const checkNames = existing?.name === draft.name.trim() ? [] : skills
  return validatePresetDraft({ name: draft.name, prompt_template: draft.prompt }, checkNames, draft.id)
    .replaceAll('预设', '技能')
}

// 只提交被修改的字段，名称与正文交给原来的预设接口，避免写两份。
export function skillPatch(draft, saved = emptySkill()) {
  const values = {
    icon: (draft.icon || '').trim(), description: draft.description.trim(),
    keywords: [...new Set(draft.keywordText.split(/[,，;；、\n]/).map(s => s.trim()).filter(Boolean))],
    inputs: draft.inputs, output: draft.output, model_id: draft.model_id || '', agent: draft.agent
  }
  return Object.fromEntries(Object.entries(values).filter(([key, value]) =>
    JSON.stringify(value) !== JSON.stringify(saved[key] ?? '')
  ))
}

// 常用始终排前面。同组首次移动时可能有相同序号，按新顺序一次写回有变化的项。
export function moveSkill(skills, skill, offset) {
  const group = skills.filter(item => item.favorite === skill.favorite)
  const index = group.findIndex(item => item.id === skill.id)
  if (index < 0 || !group[index + offset]) return {}
  group.splice(index + offset, 0, ...group.splice(index, 1))
  const patch = {}
  group.forEach((item, order) => {
    if (item.order !== order) patch[item.id] = { order }
  })
  return patch
}

export async function testSkill(stream, draft, text, signal, onDelta) {
  let done = false
  let failure = ''
  await stream({
    mode: 'test', skill_id: draft.id || undefined, text, instruction: '',
    prompt: draft.prompt, model_id: draft.model_id || ''
  }, {
    signal,
    onEvent(event) {
      if (signal.aborted || done || failure) return
      if (event.type === 'delta') onDelta(event.text)
      if (event.type === 'done') done = true
      if (event.type === 'error') failure = event.error || '测试失败'
    }
  })
  if (!signal.aborted && !done) throw new Error(failure || '连接中断，结果不完整')
}
