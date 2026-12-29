// 手动引用只保留用户选定的纯文本，不带本地路径、图片令牌、录音或其他元数据。
export const MATERIAL_LIMIT = 16
export const TEXT_LIMIT = 16000
export const TOTAL_LIMIT = 48000

export function textLength(text) {
  // 剪贴板可能有长文本，避免为计数复制整段内容。
  let count = 0
  for (const _ of text) count++
  return count
}

function dateLabel(value) {
  const date = new Date(value)
  if (!value || Number.isNaN(date.getTime())) return ''
  const pad = (n) => String(n).padStart(2, '0')
  return ` · ${pad(date.getMonth() + 1)}/${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`
}

export function recordMaterials(record) {
  return [['优化稿', record.optimized_text], ['原始稿', record.raw_text]]
    .filter(([, text]) => Boolean(text?.trim()))
    .map(([label, text]) => ({
      id: record.id,
      source: 'record',
      label: label + dateLabel(record.created_at),
      text
    }))
}

export function isTextClip(item) {
  return ['text', 'code', 'link'].includes(item?.item_type) && Boolean(item.content?.trim())
}

export function clipboardMaterial(item) {
  if (!isTextClip(item)) return null
  return {
    id: item.id,
    source: 'clipboard',
    label: '剪贴板' + dateLabel(item.updated_at || item.created_at),
    text: item.content
  }
}

export function materialChoices(source, items) {
  if (source === 'record') return items.map(recordMaterials).filter((options) => options.length)
  return items.map(clipboardMaterial).filter(Boolean).map((item) => [item])
}

export function materialError(materials) {
  if (materials.length > MATERIAL_LIMIT) return `最多添加 ${MATERIAL_LIMIT} 条材料`
  let total = 0
  for (const item of materials) {
    const size = textLength(item.text)
    if (size > TEXT_LIMIT) return `${item.label} 超过 ${TEXT_LIMIT} 字，请缩短后再添加`
    total += size
  }
  return total > TOTAL_LIMIT ? `材料总计超过 ${TOTAL_LIMIT} 字，请减少内容` : ''
}

export function sourceSkills(skills, source) {
  return skills.filter((skill) => skill.enabled && skill.inputs.includes(source))
}

export function moveToolbarSkill(toolbar, index, delta) {
  const target = index + delta
  if (target < 0 || target >= toolbar.length || index < 0 || index >= toolbar.length) return toolbar
  const next = toolbar.slice()
  next.splice(target, 0, next.splice(index, 1)[0])
  return next
}
