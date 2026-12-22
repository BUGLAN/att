// 「鼠标手势」两个下拉框的选项，范围与后端一致：
// 摇动阈值（左右来回的次数）MOUSE_SHAKE_ROUNDS_RANGE 0.75~4，自动消失（秒）MOUSE_SHAKE_HOLD_SECONDS_RANGE 1~30。

export const MOUSE_SHAKE_ROUNDS = Object.freeze([0.75, 1, 1.5, 2, 2.5, 3, 4])
export const MOUSE_SHAKE_HOLD_SECONDS = Object.freeze([1, 2, 3, 4, 5, 8, 10, 15, 30])

/** 当前值不在预设档位里（接口或手改 settings.json 写入）时也列出来，免得下拉框显示成空白。 */
export function optionsWithCurrent(presets, current) {
  const value = Number(current)
  if (!Number.isFinite(value) || presets.includes(value)) {
    return [...presets]
  }
  return [...presets, value].sort((a, b) => a - b)
}
