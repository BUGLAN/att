// 「摇动阈值」下拉框的选项（左右来回的次数），范围与后端 MOUSE_SHAKE_ROUNDS_RANGE（0.75~4）一致。

export const MOUSE_SHAKE_ROUNDS = Object.freeze([0.75, 1, 1.5, 2, 2.5, 3, 4])

/** 当前值不在预设档位里（接口或手改 settings.json 写入）时也列出来，免得下拉框显示成空白。 */
export function mouseShakeRoundOptions(current) {
  const value = Number(current)
  if (!Number.isFinite(value) || MOUSE_SHAKE_ROUNDS.includes(value)) {
    return [...MOUSE_SHAKE_ROUNDS]
  }
  return [...MOUSE_SHAKE_ROUNDS, value].sort((a, b) => a - b)
}
