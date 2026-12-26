// 文件转写「取消」的退出条件（src/composables/transcribe/fileTranscribeModel.mjs）单元测试。
// 全部用模拟时钟：网络恢复、404、持续 503、任务一直不停、正常取消，以及取消没确认时不重复提交。
import test from 'node:test'
import assert from 'node:assert/strict'

import * as model from '../src/composables/transcribe/fileTranscribeModel.mjs'

const RUNNING = { status: 'running', stage: 'asr', progress: { done_seconds: 3, heartbeat_at: 1 } }

function httpError(status, message = `HTTP ${status}`) {
  return Object.assign(new Error(message), { status })
}

/** 模拟后端：getJob / cancelJob 由用例给出；轮询超过 2000 次视为没有退出条件。 */
function harness({ getJob, cancelJob = async () => {} }) {
  const state = { clock: 0, delays: 0, gets: 0, cancels: 0, reasons: [], errors: 0 }
  const io = {
    now: () => state.clock,
    delay: async (ms) => {
      state.clock += ms
      state.delays += 1
      assert.ok(state.delays <= 2000, '轮询没有退出')
    },
    getJob: async (id) => {
      state.gets += 1
      return getJob(state, id)
    },
    cancelJob: async (id) => {
      state.cancels += 1
      return cancelJob(state, id)
    }
  }
  const poll = (options = {}) => model.pollTranscribeJob({
    jobId: 'job-1',
    ...io,
    cancelRequested: () => true,
    onCancel: (reason) => state.reasons.push(reason),
    onPollError: () => { state.errors += 1 },
    ...options
  })
  return { state, io, poll }
}

test('正常取消：只发一次取消，等到后端确认 cancelled', async () => {
  const { state, poll } = harness({
    getJob: (s) => (s.gets < 4 ? { ...RUNNING, cancel_requested: true } : { ...RUNNING, status: 'cancelled' })
  })
  assert.equal((await poll()).status, 'cancelled')
  assert.equal(state.cancels, 1)
  assert.deepEqual(state.reasons, ['requested'])
})

test('取消后查询持续 503：在限期内退出并抛「无法确认」，不当成已取消', async () => {
  const { state, poll } = harness({ getJob: () => { throw httpError(503, '服务暂不可用') } })
  await assert.rejects(poll(), (error) => {
    assert.equal(error.code, model.CANCEL_UNCONFIRMED)
    assert.match(error.message, /无法确认.*服务暂不可用/)
    return true
  })
  assert.ok(state.clock <= model.JOB_CANCEL_CONFIRM_MS + model.JOB_POLL_MAX_DELAY_MS, `用了 ${state.clock}ms`)
  assert.equal(state.cancels, 1, '取消已送达，不重复发')
})

test('取消请求一直失败：重发到限期后抛「无法确认」，即使任务状态读得到', async () => {
  const { state, poll } = harness({
    getJob: () => RUNNING,
    cancelJob: () => { throw httpError(503, '取消接口不可用') }
  })
  await assert.rejects(poll(), (error) => error.code === model.CANCEL_UNCONFIRMED && /取消接口不可用/.test(error.message))
  assert.ok(state.cancels > 1, '取消失败要重发')
  assert.ok(state.errors > 0, '取消失败要通知界面')
  assert.ok(state.clock <= model.JOB_CANCEL_CONFIRM_MS + model.JOB_POLL_MAX_DELAY_MS)
})

test('网络恢复：取消和查询先失败几次，恢复后取消送达并确认', async () => {
  let delivered = false
  const { state, poll } = harness({
    getJob: (s) => {
      if (s.gets <= 5) throw new Error('无法连接后端服务')
      return delivered ? { ...RUNNING, status: 'cancelled' } : RUNNING
    },
    cancelJob: (s) => {
      if (s.cancels <= 5) throw new Error('无法连接后端服务')
      delivered = true
    }
  })
  assert.equal((await poll()).status, 'cancelled')
  assert.equal(state.cancels, 6)
})

test('取消响应丢了但任务已标记 cancel_requested：视为送达，不再重发', async () => {
  const { state, poll } = harness({
    getJob: (s) => (s.gets < 5 ? { ...RUNNING, cancel_requested: true } : { ...RUNNING, status: 'cancelled' }),
    cancelJob: () => { throw new Error('请求超时') }
  })
  assert.equal((await poll()).status, 'cancelled')
  assert.equal(state.cancels, 1)
})

test('取消后任务已不存在（404）：立即以该错误结束，不当成已取消', async () => {
  const { state, poll } = harness({
    getJob: () => { throw httpError(404, '任务不存在或已过期') },
    cancelJob: () => { throw httpError(404, '任务不存在或已过期') }
  })
  await assert.rejects(poll(), (error) => error.status === 404)
  assert.equal(state.gets, 1)
})

test('取消期间任务恰好完成：照常返回结果', async () => {
  const { poll } = harness({ getJob: () => ({ status: 'done', result: { text: '正文' } }) })
  assert.equal((await poll()).result.text, '正文')
})

test('取消已送达但任务一直不停：到停滞上限后抛「无法确认」', async () => {
  const { state, poll } = harness({
    getJob: (s) => ({ ...RUNNING, cancel_requested: true, progress: { heartbeat_at: s.gets } })
  })
  await assert.rejects(poll({ maxStallMs: 120_000 }), (error) => error.code === model.CANCEL_UNCONFIRMED)
  assert.ok(state.clock >= 120_000 && state.clock <= 120_000 + model.JOB_POLL_MAX_DELAY_MS)
})

test('没点取消、查询一直失败：停滞后自动取消，同样有限期', async () => {
  const { state, poll } = harness({ getJob: () => { throw new Error('无法连接后端服务') } })
  await assert.rejects(poll({ cancelRequested: () => false }), (error) => error.code === model.CANCEL_UNCONFIRMED)
  assert.deepEqual(state.reasons, ['stalled'])
  assert.ok(state.clock <= model.JOB_POLL_MAX_WAIT_MS + model.JOB_CANCEL_CONFIRM_MS + 2 * model.JOB_POLL_MAX_DELAY_MS)
})

test('取消没确认的文件：旧任务确认结束前不放行重新提交，其他文件不受影响', async () => {
  let reply = () => RUNNING
  const { io } = harness({ getJob: () => reply() })
  const unconfirmed = model.createUnconfirmedJobs(io)
  unconfirmed.add('/a/1.mp3', 'job-1')

  await unconfirmed.settle('/a/2.mp3')
  // 仍在处理：拒绝
  await assert.rejects(unconfirmed.settle('/a/1.mp3'), /未重新提交/)
  // 仍然联系不上：拒绝
  reply = () => { throw httpError(503) }
  await assert.rejects(unconfirmed.settle('/a/1.mp3'), /未重新提交/)
  // 确认已取消：放行，之后不再查旧任务
  reply = () => ({ ...RUNNING, status: 'cancelled' })
  await unconfirmed.settle('/a/1.mp3')
  reply = () => assert.fail('已确认的任务不应再查')
  await unconfirmed.settle('/a/1.mp3')

  // 任务已不存在（后端重启）也算结束
  unconfirmed.add('/a/3.mp3', 'job-3')
  reply = () => { throw httpError(404) }
  await unconfirmed.settle('/a/3.mp3')
})
