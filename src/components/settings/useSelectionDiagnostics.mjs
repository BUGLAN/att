import { onScopeDispose, ref, shallowRef, watch } from 'vue'

// 页面可见但失焦时仍要更新，用户正是在别的应用里划词。
export function useSelectionDiagnostics(read, page = document) {
  const enabled = ref(false)
  const latest = shallowRef(null)
  const failed = ref(false)
  const visible = ref(!page.hidden)
  const onVisibilityChange = () => { visible.value = !page.hidden }
  page.addEventListener('visibilitychange', onVisibilityChange)
  onScopeDispose(() => page.removeEventListener('visibilitychange', onVisibilityChange))

  watch(() => enabled.value && visible.value, (active, _, onCleanup) => {
    if (!active) return
    let stopped = false
    let timer
    onCleanup(() => {
      stopped = true
      clearTimeout(timer)
    })
    failed.value = false
    async function refresh() {
      try {
        const snapshot = await read()
        if (stopped) return
        if (snapshot && snapshot.sequence !== latest.value?.sequence) latest.value = snapshot
        timer = setTimeout(refresh, 500)
      } catch {
        if (stopped) return
        failed.value = true
        enabled.value = false
      }
    }
    void refresh()
  }, { flush: 'sync' })

  return { enabled, latest, failed }
}
