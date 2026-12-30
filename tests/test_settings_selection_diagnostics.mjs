import test from 'node:test'
import assert from 'node:assert/strict'
import { effectScope } from 'vue'
import { useSelectionDiagnostics } from '../src/components/settings/useSelectionDiagnostics.mjs'

test('划词检测按需开始，空结果不清空，页面隐藏暂停，卸载取消轮询', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const page = new EventTarget()
  const scope = effectScope()
  const first = { sequence: 1, chars: 0 }
  const read = t.mock.fn(async () => null)
  read.mock.mockImplementationOnce(async () => first)
  const { enabled, latest } = scope.run(() => useSelectionDiagnostics(read, page))
  assert.equal(read.mock.callCount(), 0)
  enabled.value = true
  await Promise.resolve()
  assert.equal(latest.value, first)
  t.mock.timers.tick(500)
  await Promise.resolve()
  assert.equal(read.mock.callCount(), 2)
  assert.equal(latest.value, first)

  page.hidden = true
  page.dispatchEvent(new Event('visibilitychange'))
  t.mock.timers.tick(2000)
  assert.equal(read.mock.callCount(), 2)
  page.hidden = false
  page.dispatchEvent(new Event('visibilitychange'))
  await Promise.resolve()
  assert.equal(read.mock.callCount(), 3)
  scope.stop()
  t.mock.timers.tick(2000)
  assert.equal(read.mock.callCount(), 3)
})

test('停止检测后丢弃迟到的响应，失败可重新开始', async (t) => {
  const scope = effectScope()
  const pending = Promise.withResolvers()
  const read = t.mock.fn(async () => ({ sequence: 2 }))
  read.mock.mockImplementationOnce(() => pending.promise, 0)
  read.mock.mockImplementationOnce(() => Promise.reject(new Error()), 1)
  const { enabled, latest, failed } = scope.run(() => useSelectionDiagnostics(read, new EventTarget()))
  try {
    enabled.value = true
    enabled.value = false
    enabled.value = true
    await Promise.resolve()
    assert.equal(failed.value, true)
    assert.equal(enabled.value, false)
    enabled.value = true
    await Promise.resolve()
    assert.equal(failed.value, false)
    pending.resolve({ sequence: 1 })
    await Promise.resolve()
    assert.deepEqual(latest.value, { sequence: 2 })
  } finally {
    scope.stop()
  }
})
