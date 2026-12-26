// 串行保存。请求期间的改动合并成一次补存，执行时读取最新表单。

/**
 * 创建一个串行、只补存最新状态的异步任务队列。
 *
 * @param {() => Promise<void> | void} run 实际保存任务；调用时自行读取最新状态
 * @param {object} [options]
 * @param {(error: unknown) => void} [options.onError] 任务抛错时的兜底回调
 * @returns {{request: () => void, dispose: () => void, readonly isRunning: boolean, readonly isPending: boolean, readonly isActive: boolean}}
 */
export function createLatestSaveQueue(run, options = {}) {
  if (typeof run !== 'function') {
    throw new TypeError('createLatestSaveQueue 需要保存函数')
  }

  const onError = typeof options.onError === 'function'
    ? options.onError
    : (error) => console.error('[settings-save] 保存任务失败:', error)

  let running = false
  let pending = false
  let disposed = false

  async function drain() {
    if (running || disposed) {
      return
    }

    running = true
    try {
      while (!disposed) {
        pending = false

        try {
          await run()
        } catch (error) {
          onError(error)
        }

        if (!pending) {
          break
        }
      }
    } finally {
      running = false
    }
  }

  function request() {
    if (disposed) {
      return
    }

    pending = true
    if (!running) {
      void drain()
    }
  }

  function dispose() {
    disposed = true
    pending = false
  }

  return {
    request,
    dispose,
    get isRunning() {
      return running
    },
    get isPending() {
      return pending
    },
    get isActive() {
      return running || pending
    }
  }
}
