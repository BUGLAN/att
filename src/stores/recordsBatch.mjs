// 记录集批量操作的纯逻辑：选择只保留当前可见项，删除按 settled 结果分别更新。

export function retainVisibleRecordIds(selectedIds, records) {
  const visible = new Set((records || []).map((record) => record.id))
  return new Set([...selectedIds].filter((id) => visible.has(id)))
}

/** 后端回 404：记录已经不在（其他端删过），与文件删不掉（500）区分开 */
export function isRecordMissing(error) {
  return error?.status === 404
}

/** failedReason：第一条删除失败的原因（后端文案，没有失败时为空串） */
export function summarizeRecordDeleteResults(ids, results) {
  const deletedIds = []
  const missingIds = []
  const failedIds = []
  let failedReason = ''
  ids.forEach((id, index) => {
    const result = results[index]
    if (result?.status === 'fulfilled') {
      deletedIds.push(id)
    } else if (isRecordMissing(result?.reason)) {
      missingIds.push(id)
    } else {
      failedIds.push(id)
      failedReason ||= result?.reason?.message || ''
    }
  })
  return { deletedIds, missingIds, failedIds, failedReason }
}
