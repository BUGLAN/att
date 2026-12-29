import test from 'node:test'
import assert from 'node:assert/strict'
import { createSkillDraft, moveSkill, skillPatch, testSkill, validateSkill } from '../src/components/settings/skillLogic.mjs'

const builtin = {
  id: 'summary', name: '摘要', prompt: '总结材料', description: '简明摘要',
  enabled: true, inputs: ['selection', 'record'], keywords: ['总结', '提炼'], agent: true,
  model_id: null, output: 'preview', favorite: true, order: 2, is_builtin: true, is_preset: false
}

test('只提交用户改动的选项，不写入内置提示词和模型默认值', () => {
  const draft = createSkillDraft(builtin)
  assert.deepEqual(skillPatch(draft, builtin), {})
  draft.inputs.pop()
  draft.keywordText = ' 总结，整理, 总结；概括'
  draft.description = ' 简介 '
  draft.agent = false
  assert.deepEqual(skillPatch(draft, builtin), {
    inputs: ['selection'], keywords: ['总结', '整理', '概括'], description: '简介', agent: false
  })
  assert.deepEqual(builtin.inputs, ['selection', 'record'])
  assert.deepEqual(skillPatch(createSkillDraft()), {})
})

test('复制技能保留草稿、不覆盖原件、不复制自动调用授权，副本名合法且不重复', () => {
  const source = { ...builtin, name: '墨'.repeat(40), model_id: 'm1' }
  const first = createSkillDraft(source, [source], true)
  const next = createSkillDraft(source, [source, first], true)
  assert.notEqual(next.name, first.name)
  assert.equal(validateSkill(next, [source, first]), '')
  assert.equal(next.id, '')
  assert.equal(next.prompt, source.prompt)
  assert.equal(next.is_builtin, false)
  assert.equal(next.agent, false)
  assert.equal(next.favorite, false)
  assert.deepEqual(skillPatch(next), {
    inputs: builtin.inputs, description: builtin.description, model_id: 'm1'
  })
  next.inputs = []
  assert.match(validateSkill(next, []), /来源/)
})

test('新建技能检查提示词和名称，保留旧预设与新增内置技能同名的编辑能力', () => {
  const draft = createSkillDraft()
  assert.match(validateSkill(draft, []), /名称/)
  draft.name = '摘要'
  assert.match(validateSkill(draft, [builtin]), /已有/)
  assert.match(validateSkill(draft, []), /提示词/)
  draft.id = 'custom-old'
  draft.prompt = '旧内容'
  assert.equal(validateSkill(draft, [builtin, { ...draft }]), '')
})

test('复制技能清掉冲突词，保存时检查已启用技能的名称和关键词', () => {
  const draft = createSkillDraft(builtin, [builtin], true)
  assert.equal(draft.keywordText, '')
  draft.keywordText = '提炼'
  assert.match(validateSkill(draft, [builtin]), /摘要/)
  draft.keywordText = '整理文案'
  draft.icon = '稿'
  assert.equal(validateSkill(draft, [builtin]), '')
  assert.equal(skillPatch(draft).icon, '稿')
})

test('排序仅移动同组项目，兼容默认序号相同，按变化回写', () => {
  const skills = [builtin, { id: 'a', order: 0 }, { id: 'b', order: 0 }, { id: 'c', order: 0 }]
  assert.deepEqual(moveSkill(skills, builtin, 1), {})
  assert.deepEqual(moveSkill(skills, skills[1], -1), {})
  assert.deepEqual(moveSkill(skills, skills[1], 1), { a: { order: 1 }, c: { order: 2 } })
  assert.deepEqual(skills.map(s => s.id), ['summary', 'a', 'b', 'c'])
})

test('测试使用未保存的提示词及模型，只接收完成前增量', async () => {
  const draft = { ...createSkillDraft(), prompt: '写周报', model_id: 'm' }
  const signal = new AbortController().signal
  const events = []
  await testSkill(async (body, options) => {
    assert.deepEqual(body, { mode: 'test', skill_id: undefined, text: '测试', instruction: '', prompt: '写周报', model_id: 'm' })
    assert.equal(options.signal, signal)
    options.onEvent({ type: 'delta', text: '周一' })
    options.onEvent({ type: 'done' })
    options.onEvent({ type: 'delta', text: '迟到' })
  }, draft, '测试', signal, text => events.push(text))
  assert.deepEqual(events, ['周一'])
})

test('测试时失败与断流显式报错，取消后忽略迟到事件', async () => {
  const abort = new AbortController()
  const run = stream => testSkill(stream, builtin, '原文', abort.signal, () => assert.fail('不应写入结果'))
  await assert.rejects(run(async () => {}), /不完整/)
  await assert.rejects(run(async (_, { onEvent }) => onEvent({ type: 'error', error: '模型不可用' })), /模型不可用/)
  await run(async (_, { onEvent }) => {
    abort.abort()
    onEvent({ type: 'delta', text: '迟到' })
  })
})
