// 剪贴板删除结果 → 提示文案：删掉的、已不存在的、文件删不掉而保留的分开说。

const FAILURE_DURATION_MS = 6000

/** 单条删除出错：404 是条目已经不在（别处删过或自动清理了），其余带上后端给的原因。 */
export function describeRemoveError(error) {
  if (error?.status === 404) {
    return { text: '剪贴板记录已不存在', tone: 'warn' }
  }
  return { text: `删除剪贴板记录失败：${error?.message}`, tone: 'error', duration: FAILURE_DURATION_MS }
}

function describeRest({ missing, failed, failed_reason: reason }) {
  const toasts = []
  if (missing) {
    toasts.push({ text: `${missing} 条剪贴板记录已不存在`, tone: 'warn' })
  }
  if (failed) {
    toasts.push({ text: `${failed} 条剪贴板记录删除失败：${reason}`, tone: 'error', duration: FAILURE_DURATION_MS })
  }
  return toasts
}

/** 批量删除的结果，按先后要弹的提示。 */
export function describeBulkRemoval(result) {
  const done = result.deleted ? [{ text: `已删除 ${result.deleted} 条剪贴板记录`, tone: 'success' }] : []
  return [...done, ...describeRest(result)]
}

/** 清空历史的结果；只有全都删不掉时才不说「已清空」。 */
export function describeClear(result) {
  const { deleted, kept, failed } = result
  const text = kept ? `已清空 ${deleted} 条，保留置顶与收藏 ${kept} 条` : `已清空 ${deleted} 条`
  const done = deleted || !failed ? [{ text, tone: 'success' }] : []
  return [...done, ...describeRest(result)]
}
