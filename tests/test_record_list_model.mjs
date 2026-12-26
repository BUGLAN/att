// 录音记录列表展示模型（src/components/records/recordListModel.mjs）单元测试。
// 覆盖：按天分组与标题、时刻 / 时长格式、行内状态只在需要时出现。
import test from 'node:test'
import assert from 'node:assert/strict'

import {
  DATE_RANGE_OPTIONS,
  STATUS_FILTER_OPTIONS,
  dateRangeFor,
  dayLabel,
  formatClock,
  formatRecordDuration,
  groupRecordsByDay,
  localDateString,
  recordStatusMeta
} from '../src/components/records/recordListModel.mjs'
import {
  retainVisibleRecordIds,
  summarizeRecordDeleteResults
} from '../src/stores/recordsBatch.mjs'

const now = new Date(2026, 9, 31, 9, 40)

test('分组标题：今天 / 昨天 / 本年月日 / 跨年带年份', () => {
  assert.equal(dayLabel(new Date(2026, 9, 31, 0, 1), now), '今天')
  assert.equal(dayLabel(new Date(2026, 9, 30, 23, 59), now), '昨天')
  assert.equal(dayLabel(new Date(2026, 9, 29, 8), now), '10 月 29 日')
  assert.equal(dayLabel(new Date(2025, 11, 31), now), '2025 年 12 月 31 日')
  assert.equal(dayLabel('not a date', now), '更早')
})

test('按天分组：保持顺序，相邻同日合并', () => {
  const records = [
    { id: 1, created_at: new Date(2026, 9, 31, 9).toISOString() },
    { id: 2, created_at: new Date(2026, 9, 31, 8).toISOString() },
    { id: 3, created_at: new Date(2026, 9, 30, 20).toISOString() },
    { id: 4, created_at: new Date(2026, 9, 28, 20).toISOString() }
  ]
  const groups = groupRecordsByDay(records, now)
  assert.deepEqual(groups.map((group) => group.label), ['今天', '昨天', '10 月 28 日'])
  assert.deepEqual(groups[0].records.map((record) => record.id), [1, 2])
  assert.deepEqual(groupRecordsByDay([], now), [])
})

test('时刻与时长格式', () => {
  assert.equal(formatClock(new Date(2026, 9, 31, 7, 5)), '07:05')
  assert.equal(formatClock(''), '--:--')
  assert.equal(formatRecordDuration(71.6), '1:11')
  assert.equal(formatRecordDuration(8), '0:08')
  assert.equal(formatRecordDuration(undefined), '0:00')
})

test('行内状态：常态不标，进行中 / 失败 / 已编辑才标', () => {
  assert.equal(recordStatusMeta({ status: 'optimized' }), null)
  assert.equal(recordStatusMeta({ status: 'transcribed' }), null)
  assert.equal(recordStatusMeta({ status: 'transcribed' }, { optimizing: true }).text, '优化中')
  assert.equal(recordStatusMeta({ status: 'transcribing' }).text, '转写中')
  assert.equal(recordStatusMeta({ status: 'failed', is_modified: true }).text, '失败')
  assert.equal(recordStatusMeta({ status: 'optimized', is_modified: true }).text, '已编辑')
})

test('识别警告随原稿保留，手动优化后仍可见，完整重识别后清除', () => {
  const record = { status: 'transcribed', engine: 'doubao_ime_asr', asr_warnings: ['分段失败'] }
  for (const status of ['transcribed', 'optimized']) {
    assert.deepEqual(recordStatusMeta({ ...record, status }), {
      text: '识别不完整', dot: 'warn', title: '豆包输入法语音 · 分段失败'
    })
  }
  assert.equal(recordStatusMeta({ ...record, asr_warnings: [] }), null)
})

test('行内状态：没听到人声的记录带原因标记', () => {
  const note = '没有听到人声，识别结果未优化、未输入'
  const meta = recordStatusMeta({ status: 'transcribed', error: note })
  assert.equal(meta.text, '未听到人声')
  assert.equal(meta.dot, 'warn')
  assert.equal(meta.title, note)
  assert.equal(recordStatusMeta({ status: 'transcribed', error: '网络错误' }), null)
})

test('行内状态：文件转写识别不完整的记录带原因标记', () => {
  const meta = recordStatusMeta({ status: 'optimized', is_modified: true, asr_warnings: ['第 1/3 段识别失败', '第 3/3 段识别失败'] })
  assert.deepEqual(meta, { text: '识别不完整', dot: 'warn', title: '第 1/3 段识别失败\n第 3/3 段识别失败' })
  assert.equal(recordStatusMeta({ status: 'transcribed', asr_warnings: [] }), null)
})

test('日期筛选：预设换算成本地日期范围，自定义可只填一端、颠倒自动对调', () => {
  const at = new Date(2026, 10, 21, 0, 30) // 2026-11-21 00:30，本地时间
  assert.equal(localDateString(at), '2026-11-21')
  assert.deepEqual(dateRangeFor('all', at), { date_from: '', date_to: '' })
  assert.deepEqual(dateRangeFor('today', at), { date_from: '2026-11-21', date_to: '2026-11-21' })
  assert.deepEqual(dateRangeFor('7d', at), { date_from: '2026-11-15', date_to: '2026-11-21' })
  assert.deepEqual(dateRangeFor('30d', at), { date_from: '2026-10-23', date_to: '2026-11-21' })
  assert.deepEqual(dateRangeFor('custom', at, { from: '2026-11-10' }), { date_from: '2026-11-10', date_to: '' })
  assert.deepEqual(dateRangeFor('custom', at, { from: '2026-11-20', to: '2026-11-01' }), {
    date_from: '2026-11-01',
    date_to: '2026-11-20'
  })
  assert.deepEqual(dateRangeFor('custom', at, { from: 'bad' }), { date_from: '', date_to: '' })
  assert.deepEqual(DATE_RANGE_OPTIONS.map((option) => option.value), ['all', 'today', '7d', '30d', 'custom'])
  assert.deepEqual(STATUS_FILTER_OPTIONS.map((option) => option.value), ['', 'transcribed', 'optimized', 'failed'])
})

test('记录集选择：筛选或翻页后只保留当前页可见项', () => {
  const selected = new Set(['a', 'b', 'old'])
  const next = retainVisibleRecordIds(selected, [{ id: 'a' }, { id: 'c' }])
  assert.deepEqual([...next], ['a'])
  assert.deepEqual([...selected], ['a', 'b', 'old'], '返回新集合，不修改原选择')
})

test('批量删除：按 allSettled 结果区分成功、已不存在与删不掉的', () => {
  const rejected = (status, message) => ({ status: 'rejected', reason: Object.assign(new Error(message), { status }) })
  const summary = summarizeRecordDeleteResults(['a', 'b', 'c', 'd', 'e'], [
    { status: 'fulfilled' },
    rejected(500, '录音文件无法删除：文件被占用'),
    rejected(404, '记录不存在'),
    { status: 'fulfilled' },
    rejected(undefined, '无法连接后端服务')
  ])
  assert.deepEqual(summary, {
    deletedIds: ['a', 'd'],
    missingIds: ['c'],
    failedIds: ['b', 'e'],
    failedReason: '录音文件无法删除：文件被占用'
  })
  assert.equal(summarizeRecordDeleteResults(['a'], [{ status: 'fulfilled' }]).failedReason, '')
})

