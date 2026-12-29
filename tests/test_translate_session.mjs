// 划词翻译会话（src/components/translate/translateSession.mjs）单元测试。
// 覆盖：译文先于解读、旧请求晚到不覆盖新内容、换选清空对话、模式切换不重跑译文、追问上下文、出错保留内容并可重试。
import test from 'node:test'
import assert from 'node:assert/strict'

import {
  buildRequest,
  canAsk,
  createSessionState,
  createTranslateController,
  errorAction,
  inputKeyIntent,
  isTerm,
  shouldCollapse,
  termLines
} from '../src/components/translate/translateSession.mjs'

/** 可控的假请求：每次调用登记一条，由测试决定何时出字、完成或出错。 */
function fakeStream() {
  const calls = []
  const stream = (body, { signal, onEvent }) => new Promise((resolve, reject) => {
    const call = {
      body,
      signal,
      delta: (text) => onEvent({ type: 'delta', text }),
      finish: (text = '') => {
        if (text) onEvent({ type: 'delta', text })
        onEvent({ type: 'done' })
        resolve()
        return settle()
      },
      fail: (code, error) => {
        onEvent({ type: 'error', code, error })
        resolve()
        return settle()
      },
      drop: () => {
        resolve()
        return settle()
      },
      reject: (error) => {
        reject(error)
        return settle()
      }
    }
    signal.addEventListener('abort', () => reject(Object.assign(new Error('已取消'), { cancelled: true })))
    calls.push(call)
  })
  return { stream, calls }
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

function setup(overrides = {}) {
  const { stream, calls } = fakeStream()
  const state = createSessionState()
  const controller = createTranslateController(state, { stream })
  void controller.open({ id: 1, kind: 'text', text: 'Backpropagation', mode: 'learn', ...overrides })
  return { state, controller, calls }
}

test('学习解读：译文先出，完成后再请求解读', async () => {
  const { state, calls } = setup()
  assert.equal(calls.length, 1)
  assert.equal(calls[0].body.stage, 'translate')
  calls[0].delta('反向')
  assert.equal(state.translation.text, '反向')
  assert.equal(state.explanation.status, 'idle', '译文没完成前不请求解读')
  await calls[0].finish('传播')
  assert.equal(calls[1].body.stage, 'explain')
  assert.equal(calls[1].body.translation, '反向传播')
  await calls[1].finish('### 定义')
  assert.equal(state.explanation.text, '### 定义')
  assert.equal(state.translation.text, '反向传播', '解读不混进译文')
  assert.equal(state.busy, '')
})

test('快速翻译：只请求译文；切到解读时只补解读，不重跑译文', async () => {
  const { state, controller, calls } = setup({ mode: 'quick' })
  await calls[0].finish('反向传播')
  assert.equal(calls.length, 1)
  void controller.setMode('learn')
  await settle()
  assert.deepEqual(calls.map((call) => call.body.stage), ['translate', 'explain'])
  void controller.setMode('quick')
  await settle()
  assert.ok(calls[1].signal.aborted, '切回快速翻译时停掉正在出的解读')
  assert.equal(state.explanation.status, 'idle')
  assert.equal(state.error, null)
})

test('换选别的文字：旧请求中止，晚到的内容不覆盖，对话清空', async () => {
  const { state, controller, calls } = setup({ mode: 'quick' })
  await calls[0].finish('反向传播')
  void controller.ask('为什么？')
  await calls[1].finish('因为链式法则')
  assert.equal(state.turns.length, 1)

  void controller.retranslate()
  const stale = calls[2]
  void controller.open({ id: 2, kind: 'text', text: 'under the hood', mode: 'quick' })
  assert.ok(stale.signal.aborted)
  stale.delta('旧结果')
  await settle()
  assert.equal(state.translation.text, '')
  assert.deepEqual(state.turns, [])
  await calls[3].finish('在幕后')
  assert.equal(state.translation.text, '在幕后')
  assert.equal(state.error, null, '中止不算出错')
})

test('连续追问：带上原文、译文、解读和本轮对话', async () => {
  const { state, controller, calls } = setup()
  await calls[0].finish('反向传播')
  assert.equal(canAsk(state), false, '解读还在出')
  assert.equal(await controller.ask('插队'), false)
  await calls[1].finish('从输出层往回算')
  void controller.ask('  为什么要从后往前计算？ ')
  assert.equal(calls[2].body.question, '为什么要从后往前计算？')
  assert.deepEqual(calls[2].body.history, [])
  await calls[2].finish('因为链式法则')
  void controller.ask('能用数字举例吗？')
  assert.deepEqual(calls[3].body.history, [{ question: '为什么要从后往前计算？', answer: '因为链式法则' }])
  assert.equal(calls[3].body.explanation, '从输出层往回算')
  assert.equal(await controller.ask('   '), false)
})

test('停止生成：保留已出内容，可以继续追问', async () => {
  const { state, controller, calls } = setup({ mode: 'quick' })
  await calls[0].finish('反向传播')
  void controller.ask('讲讲原理')
  calls[1].delta('先算')
  controller.stop()
  await settle()
  assert.ok(calls[1].signal.aborted)
  assert.deepEqual([state.turns[0].status, state.turns[0].text, state.busy], ['stopped', '先算', ''])
  assert.equal(state.error, null)
  assert.ok(canAsk(state))
})

test('停止译文后不再接着请求解读', async () => {
  const { state, controller, calls } = setup()
  calls[0].delta('反')
  controller.stop()
  await settle()
  assert.equal(calls.length, 1)
  assert.equal(state.translation.status, 'stopped')
})

test('译文失败：保留原文，给出原因，可重试', async () => {
  const { state, controller, calls } = setup({ mode: 'quick' })
  await calls[0].fail('timeout', '请求超时')
  assert.equal(state.text, 'Backpropagation')
  assert.deepEqual(state.error, { stage: 'translate', code: 'timeout', message: '请求超时' })
  void controller.retry()
  assert.equal(state.error, null)
  await calls[1].finish('反向传播')
  assert.equal(state.translation.text, '反向传播')
})

test('解读失败：译文不受影响，重试只重跑解读', async () => {
  const { state, controller, calls } = setup()
  await calls[0].finish('反向传播')
  await calls[1].fail('output_truncated', '内容不完整')
  assert.equal(state.translation.status, 'done')
  void controller.retry()
  assert.equal(calls[2].body.stage, 'explain')
})

test('追问失败：重试用同一个问题，失败的那轮不进历史', async () => {
  const { state, controller, calls } = setup({ mode: 'quick' })
  await calls[0].finish('反向传播')
  void controller.ask('为什么？')
  calls[1].delta('半句')
  await calls[1].fail('timeout', '请求超时')
  void controller.retry()
  assert.equal(calls[2].body.question, '为什么？')
  assert.deepEqual(calls[2].body.history, [])
  await calls[2].finish('因为链式法则')
  assert.equal(state.turns.length, 1)
  assert.equal(state.turns[0].text, '因为链式法则')
})

test('连接断开没有收尾事件：不能当成完整结果', async () => {
  const { state, calls } = setup({ mode: 'quick' })
  calls[0].delta('半截')
  await calls[0].drop()
  assert.equal(state.translation.status, 'error')
  assert.match(state.error.message, /不完整/)

  const network = setup({ mode: 'quick' })
  await network.calls[0].reject(new Error('无法连接后端服务'))
  assert.equal(network.state.error.message, '无法连接后端服务')
})

test('换目标语言和模型：用当前原文重译，不需要重新选中', async () => {
  const { state, controller, calls } = setup({ mode: 'quick' })
  await calls[0].finish('反向传播')
  void controller.retranslate({ targetLang: 'ja' })
  assert.equal(calls[1].body.target_lang, 'ja')
  assert.equal(calls[1].body.text, 'Backpropagation')
  void controller.retranslate({ modelId: 'mdl-2' })
  assert.equal(calls[2].body.model_id, 'mdl-2')
  assert.equal(state.targetLang, 'ja')
})

test('关窗：中止请求并清空全部内容', async () => {
  const { state, controller, calls } = setup()
  calls[0].delta('反向')
  controller.reset()
  await settle()
  assert.ok(calls[0].signal.aborted)
  assert.deepEqual(state, createSessionState())
})

test('请求体只带这一阶段需要的内容', () => {
  const state = { ...createSessionState(), text: 'hello', translation: { text: '你好', status: 'done' } }
  assert.deepEqual(Object.keys(buildRequest(state, 'translate')).sort(), ['explain_lang', 'model_id', 'source_lang', 'stage', 'target_lang', 'text'])
  assert.equal(buildRequest(state, 'explain').translation, '你好')
  assert.equal(buildRequest({ ...state, mode: 'quick', explanation: { text: '旧解读', status: 'done' } }, 'chat', '?').explanation, '', '快速模式不带隐藏的解读')
})

test('原文排版：词条与长段落', () => {
  for (const text of ['ubiquitous', 'under the hood', 'Backpropagation']) assert.ok(isTerm(text), text)
  for (const text of ['It works.', 'one\ntwo', 'the more data a model is trained on']) assert.equal(isTerm(text), false, text)
  assert.equal(shouldCollapse('short sentence.'), false)
  assert.ok(shouldCollapse('a'.repeat(200)))
  assert.ok(shouldCollapse('1\n2\n3\n4'))
})

test('词条译文分行：音标、词性、普通行', () => {
  assert.deepEqual(termLines('英 /juːˈbɪkwɪtəs/　美 /juːˈbɪkwɪtəs/\nadj. 无处不在的；普遍存在的\n\n在幕后'), [
    { type: 'phonetic', text: '英 /juːˈbɪkwɪtəs/　美 /juːˈbɪkwɪtəs/' },
    { type: 'entry', pos: 'adj.', text: '无处不在的；普遍存在的' },
    { type: 'plain', text: '在幕后' }
  ])
  assert.equal(termLines('反向传播（Backpropagation）')[0].type, 'plain')
})

test('输入框按键：Enter 发送、Shift+Enter 换行、组字中的按键归输入法', () => {
  assert.equal(inputKeyIntent({ key: 'Enter' }), 'send')
  assert.equal(inputKeyIntent({ key: 'Enter', shiftKey: true }), null)
  assert.equal(inputKeyIntent({ key: 'Enter', isComposing: true }), null)
  assert.equal(inputKeyIntent({ key: 'Escape', keyCode: 229 }), null)
  assert.equal(inputKeyIntent({ key: 'Escape' }), 'close')
})

test('出错动作：没配模型去设置，模型已删除不给重试', () => {
  assert.equal(errorAction(null), null)
  assert.deepEqual(errorAction({ code: 'no_model', message: '请先配置 LLM 服务' }), { type: 'settings', label: '去配置' })
  assert.equal(errorAction({ code: 'model_not_found', message: '选定的翻译模型已被删除，请重新选择模型' }), null)
  assert.equal(errorAction({ code: 'timeout', message: '' }).type, 'retry')
})
