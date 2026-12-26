import test from 'node:test'
import assert from 'node:assert/strict'

import { describeBulkRemoval, describeClear, describeRemoveError } from '../src/utils/clipboardRemoval.mjs'

const texts = (toasts) => toasts.map(({ text, tone }) => [tone, text])

test('单条删除出错：已不存在与文件删不掉分开提示', () => {
  assert.equal(describeRemoveError(Object.assign(new Error('Clipboard item not found'), { status: 404 })).tone, 'warn')
  const busy = describeRemoveError(Object.assign(new Error('图片无法删除：被占用'), { status: 500 }))
  assert.equal(busy.tone, 'error')
  assert.equal(busy.text, '删除剪贴板记录失败：图片无法删除：被占用')
})

test('批量删除：删掉的、已不存在的、删不掉的各说各的', () => {
  assert.deepEqual(texts(describeBulkRemoval({ deleted: 3, missing: 0, failed: 0, failed_reason: null })), [
    ['success', '已删除 3 条剪贴板记录']
  ])
  assert.deepEqual(texts(describeBulkRemoval({ deleted: 1, missing: 2, failed: 1, failed_reason: '图片无法删除：被占用' })), [
    ['success', '已删除 1 条剪贴板记录'],
    ['warn', '2 条剪贴板记录已不存在'],
    ['error', '1 条剪贴板记录删除失败：图片无法删除：被占用']
  ])
  assert.deepEqual(texts(describeBulkRemoval({ deleted: 0, missing: 0, failed: 1, failed_reason: '被占用' })), [
    ['error', '1 条剪贴板记录删除失败：被占用']
  ])
})

test('清空历史：全都删不掉时不说已清空', () => {
  assert.deepEqual(texts(describeClear({ deleted: 4, kept: 2, missing: 0, failed: 0, failed_reason: null })), [
    ['success', '已清空 4 条，保留置顶与收藏 2 条']
  ])
  assert.deepEqual(texts(describeClear({ deleted: 0, kept: 0, missing: 0, failed: 0, failed_reason: null })), [
    ['success', '已清空 0 条']
  ])
  assert.deepEqual(texts(describeClear({ deleted: 0, kept: 2, missing: 0, failed: 1, failed_reason: '被占用' })), [
    ['error', '1 条剪贴板记录删除失败：被占用']
  ])
})
