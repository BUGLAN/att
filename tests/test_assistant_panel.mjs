import assert from 'node:assert/strict'
import test from 'node:test'
import {
  assistantRequest,
  availableSkills,
  createAssistantController,
  createAssistantState,
  matchSkill,
  requestsClipboard
} from '../src/components/translate/assistantSession.mjs'

const skill = {
  id: 'polish', name: '润色', keywords: ['改写', 'Edit'], output: 'replace', enabled: true,
  inputs: ['selection', 'session', 'record'], agent: true
}
const material = { source: 'record', id: 'abc', label: '录音原稿', text: '原稿' }
const selection = { id: 9, text: '原文', can_replace: true }

test('只读区域的改写预览不会重跑技能，追问包含本次原文和结果', () => {
  const state = createAssistantState({ id: 3, text: '段落', preview: { instruction: '格式化', result: '新段落' } })
  assert.equal(state.canReplace, false)
  assert.equal(state.canInsert, false)
  const req = assistantRequest(state, { instruction: '再简洁一些' })
  assert.deepEqual(req.history, [{question:'格式化', answer:'新段落'}])
  assert.equal(req.text,'段落')
  assert.equal(req.mode,'chat')
})

test('仅名称、别名和标点分隔的开头直达技能，历史要求保留整句', () => {
  for (const input of [' 润色。', '，改写！', 'EDIT']) {
    assert.deepEqual(matchSkill([skill], input), { skill, instruction: '' })
  }
  assert.deepEqual(matchSkill([skill], 'edit: 更正式。'), { skill, instruction: '更正式。' })
  for (const input of ['润色这段话', '如何润色？', '改写，昨天的录音', '润色，查找剪贴板历史里的方案']) {
    assert.equal(matchSkill([skill], input), null)
  }
  assert.equal(matchSkill([{ ...skill, enabled: false }], '润色'), null)
  assert.equal(matchSkill([skill, { ...skill, id: 'another' }], '润色'), null)
})

test('只有当前指令明确提及当前剪贴板才读取，不把历史查询当成当前内容', () => {
  for (const text of ['结合当前剪贴板整理需求', '刚才复制的内容', '翻译现在的剪切板']) {
    assert.equal(requestsClipboard(text), true)
  }
  for (const text of ['总结', '查询剪贴板历史', '清空当前剪贴板', '不要读取当前剪贴板', '如何读取刚复制的内容？']) {
    assert.equal(requestsClipboard(text), false)
  }
})

test('只显示支持当前材料的启用技能，空态使用会话', () => {
  const skills = [skill, { ...skill, enabled: false }, { ...skill, inputs: ['selection'] }]
  const state = createAssistantState({})
  assert.deepEqual(availableSkills(skills, state), [skill])
  state.text = '选区'
  assert.equal(availableSkills(skills, state).length, 2)
  state.materials.push(material)
  assert.deepEqual(availableSkills(skills, state), [skill])
  state.materials.push({ source: 'clipboard' })
  assert.deepEqual(availableSkills(skills, state), [])
})

test('只发送显式材料和已完成问答，材料快照不携带其他字段', () => {
  const state = createAssistantState({ ...selection, materials: [{ ...material, path: '本机路径' }] })
  assert.equal(assistantRequest(state, {}).mode, 'auto')
  assert.equal(assistantRequest(state, { agent: true }).mode, 'agent')
  assert.equal(assistantRequest(state, { skill }).mode, 'skill')
  for (const status of ['done', 'error', 'stopped', 'streaming']) state.turns.push({ question: status, text: '回答', status })
  const body = assistantRequest(state, { instruction: '继续', modelId: 'test' })
  assert.equal(body.mode, 'chat')
  assert.equal(body.text, '原文')
  assert.equal(body.model_id, 'test')
  assert.deepEqual(body.history, [{ question: 'done', answer: '回答' }])
  assert.deepEqual(body.materials, [material])
})

function setup(session = selection, fail = false) {
  const writes = []
  const calls = []
  const state = createAssistantState(session)
  const controller = createAssistantController(state, {
    stream: (body, { signal, onEvent }) => new Promise(resolve => {
      calls.push({ signal, emit: onEvent, finish(text = '结果') {
        onEvent({ type: 'delta', text })
        onEvent({ type: 'done' })
        resolve()
      }, drop: resolve })
    }),
    output: async (...args) => {
      writes.push(args)
      if (fail) throw new Error('选区已变化')
    }
  })
  return { writes, state, controller, calls }
}

test('允许调度的技能仍可显式写回，原位操作成功后不重复替换', async () => {
  const { state, controller, writes, calls } = setup()
  const request = controller.send({ skill })
  calls[0].emit({ type: 'skill', skill_id: skill.id, name: skill.name })
  calls[0].emit({ type: 'delta', text: '前缀' })
  assert.equal(writes.length, 0)
  calls[0].finish()
  await request
  await controller.write('replace')
  assert.deepEqual(writes, [[9, 'replace', '前缀结果']])
  assert.equal(state.canReplace, false)
})

test('自动分派、换技能、组合材料、查询、重试、手动预览都不自动写回', async () => {
  for (const options of [{}, { skill, agent: true }, { skill, previewOnly: true }, { skill, output: 'preview' },
    { skill, mixed: true }, { skill, changed: true }, { skill, search: true }]) {
    const { state, controller, writes, calls } = setup()
    if (options.mixed) state.materials.push(material)
    const request = controller.send(options)
    if (options.changed) calls[0].emit({ type: 'skill', skill_id: 'another' })
    if (options.search) calls[0].emit({ type: 'status', text: '读取中', source: '录音 1' })
    calls[0].finish()
    await request
    if (options.search) assert.deepEqual(state.turns[0].sources, ['录音 1'])
    assert.deepEqual(writes, [])
    await controller.write('copy')
    assert.deepEqual(writes, [[9, 'copy', '结果']])
  }
})

test('关窗或停止后旧请求即使完成，也不会干扰后续请求或写回', async () => {
  const { state, controller, writes, calls } = setup()
  const request = controller.send({ skill })
  calls[0].emit({ type: 'delta', text: '片段' })
  controller.stop()
  assert.equal(calls[0].signal.aborted, true)
  const next = controller.send({ instruction: '继续' })
  calls[0].finish()
  await request
  assert.equal(state.turns[0].text, '片段')
  assert.equal(state.turns[0].status, 'stopped')
  assert.ok(state.busy)
  calls[1].finish()
  await next
  assert.deepEqual(writes, [])
})

test('中断、出错、空响应都禁用自动和手动输出', async () => {
  for (const variant of ['drop', 'error', 'empty']) {
    const { state, controller, writes, calls } = setup()
    const request = controller.send({ skill })
    if (variant !== 'empty') calls[0].emit({ type: 'delta', text: '片段' })
    if (variant === 'error') calls[0].emit({ type: 'error', code: 'output_truncated', error: '截断' })
    if (variant === 'drop') calls[0].drop()
    else calls[0].finish('')
    await request
    assert.ok(state.error)
    await controller.write('copy')
    assert.deepEqual(writes, [])
  }
})

test('写回失败和来源失效都保留结果及提示', async () => {
  for (const can_replace of [true, false]) {
    const { state, controller, writes, calls } = setup({ ...selection, can_replace }, true)
    const request = controller.send({ skill })
    calls[0].finish()
    await request
    assert.equal(writes.length, Number(can_replace))
    assert.equal(state.turns[0].text, '结果')
    if (can_replace) assert.match(state.error.message, /选区已变化/)
    else assert.match(state.feedback, /保留预览/)
  }
})
