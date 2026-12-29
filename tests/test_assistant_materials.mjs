import assert from 'node:assert/strict'
import test from 'node:test'
import {
  clipboardMaterial,
  materialChoices,
  materialError,
  moveToolbarSkill,
  recordMaterials,
  sourceSkills,
  textLength
} from '../src/components/assistant/materials.mjs'

test('录音默认优化稿、可换原始稿，跳过空正文且不附带路径或音频', () => {
  const record = {
    id: 'r1', raw_text: ' 初稿 ', optimized_text: '修订', source_file: '/private', audio: 'sample.flac',
    created_at: '2026-03-09T18:01:10'
  }
  const options = recordMaterials(record)
  assert.deepEqual(options, [
    { source: 'record', id: 'r1', text: '修订', label: '优化稿 · 03/09 18:01' },
    { source: 'record', id: 'r1', text: ' 初稿 ', label: '原始稿 · 03/09 18:01' }
  ])
  record.optimized_text = '新修订'
  assert.equal(options[0].text, '修订', '勾选后内容固定')
  assert.deepEqual(materialChoices('record', [{}, { id: 'r2', optimized_text: '  ', raw_text: '稿' }]), [
    [{ source: 'record', id: 'r2', text: '稿', label: '原始稿' }]
  ])
})

test('剪贴板只带纯文本，跳过图片令牌、文件路径、空内容与未知类型', () => {
  for (const item_type of ['image', 'file', 'unknown']) {
    assert.equal(clipboardMaterial({ item_type, content: '/private' }), null)
  }
  assert.equal(clipboardMaterial({ item_type: 'code', content: '\n' }), null)
  const content = '  内容\n'
  const items = ['text', 'link', 'code'].map((item_type) => ({
    id: item_type, item_type, content, metadata: { image_path: 'private' }, summary: '截断'
  }))
  assert.deepEqual(materialChoices('clipboard', items).flat(), items.map(({ id }) => ({
    id, source: 'clipboard', label: '剪贴板', text: content
  })))
})

test('按 Unicode 字符计数，材料条数、单条字数和总字数都包含边界', () => {
  const one = { label: '稿', text: '𠀀'.repeat(16000) }
  assert.equal(textLength(one.text), 16000)
  assert.equal(materialError([one, one, one]), '')
  assert.match(materialError([one, one, one, { text: '字' }]), /48000/)
  assert.match(materialError([{ ...one, text: one.text + '字' }]), /16000/)
  const group = Array(16).fill({ text: '字' })
  assert.equal(materialError(group), '')
  assert.match(materialError([...group, one]), /16 条/)
})

test('按来源列出启用技能，保留服务端排序和自定义技能', () => {
  const skills = [
    { id: 'custom', enabled: true, inputs: ['record', 'selection'] },
    { id: 'disabled', enabled: false, inputs: ['selection'] },
    { id: 'translate', enabled: true, inputs: ['selection', 'clipboard'] }
  ]
  assert.deepEqual(sourceSkills(skills, 'selection'), [skills[0], skills[2]])
  assert.deepEqual(sourceSkills(skills, 'record'), [skills[0]])
  assert.deepEqual(sourceSkills(skills, 'clipboard'), [skills[2]])
})

test('常用技能按索引移动且不修改已保存的配置，边界不可越过', () => {
  const toolbar = Object.freeze(['a', 'b', 'c', 'd'])
  assert.deepEqual(moveToolbarSkill(toolbar, 1, 1), ['a', 'c', 'b', 'd'])
  assert.deepEqual(moveToolbarSkill(toolbar, 1, -1), ['b', 'a', 'c', 'd'])
  assert.equal(moveToolbarSkill(toolbar, 0, -1), toolbar)
  assert.equal(moveToolbarSkill(toolbar, 3, 1), toolbar)
})
