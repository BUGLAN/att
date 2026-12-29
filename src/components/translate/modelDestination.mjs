// 翻译内容会发给谁：设置页据此写明发送对象（不依赖 Vue，供单测锁定）。

const LOCAL_HOSTS = new Set(['localhost', '127.0.0.1', '::1', '[::1]', '0.0.0.0'])

function hostOf(base) {
  try {
    return new URL(base).hostname
  } catch {
    return ''
  }
}

/** 实际会用到的模型：指定的 → 默认的 → 第一个（与 Rust 侧 resolve_model 一致；指定的已删除时返回 null）。 */
export function effectiveModel(models = [], modelId = '', defaultModelId = '') {
  if (modelId) return models.find((model) => model.id === modelId) || null
  return models.find((model) => model.id === defaultModelId) || models[0] || null
}

/**
 * @param {{ provider?: string, name?: string, api_base?: string | null } | null} profile 模型所属的供应商档案
 * @param {Array<{ id: string, name?: string, default_base_url?: string }>} providers 服务商目录
 * @returns {{ local: boolean, name: string, host: string } | null}
 */
export function modelDestination(profile, providers = []) {
  if (!profile) return null
  const provider = providers.find((item) => item.id === profile.provider)
  const host = hostOf(profile.api_base || provider?.default_base_url || '')
  const local = LOCAL_HOSTS.has(host) || (!host && profile.provider === 'ollama')
  return { local, name: profile.name || provider?.name || profile.provider || '', host }
}

export function modelLabel(model) {
  return model ? model.display_name || model.model || '' : ''
}
