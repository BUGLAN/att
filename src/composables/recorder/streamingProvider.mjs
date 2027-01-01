// 真流式录音的 provider 展示名（纯查表，无副作用，可被 Node 直接单测）。

// provider 在录音界面上的展示名（文案不再写死 Qwen）
const STREAMING_PROVIDER_LABELS = Object.freeze({
  qwen_asr: 'Qwen 流式',
  doubao_asr: '豆包在线流式',
  doubao_ime_asr: '豆包输入法流式',
  qwen4_asr: '百炼 Qwen 4 流式',
  wetype_asr: '微信输入法流式'
})

/**
 * 真流式 provider 的展示名；未知 provider 回落到通用文案。
 */
export function deriveStreamingProviderLabel(provider) {
  return STREAMING_PROVIDER_LABELS[provider] || '流式'
}
