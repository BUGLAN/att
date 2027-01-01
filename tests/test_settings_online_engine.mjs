// 在线识别引擎卡片状态（src/components/settings/onlineEngineStatus.mjs）单元测试。
//
// 锁死的真实问题：填一个假 Token，卡片和首页都显示「已配置 / 已就绪」，要到录音时才失败。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFile } from 'node:fs/promises'
import { registerHooks } from 'node:module'

import {
  credentialNote,
  isOnlineProvider,
  isWetypeProvider,
  needsCredentialCheck,
  onlineEngineChip,
  requiresCredential,
  wetypeEngineChip,
  WETYPE_PROVIDER
} from '../src/components/settings/onlineEngineStatus.mjs'

const credentialHookSource = await readFile(new URL('../src/composables/useAsrCredentialCheck.js', import.meta.url), 'utf8')
const credentialHookUrl = `data:text/javascript;base64,${Buffer.from(credentialHookSource).toString('base64')}`
const onlineEngineStatusUrl = new URL('../src/components/settings/onlineEngineStatus.mjs', import.meta.url).href
const vueModuleUrl = import.meta.resolve('vue')
const virtualModules = new Map([
  ['@/composables/useElectron', 'export function useElectron() { return { api: globalThis.__asrTestApi } }'],
  ['@/stores/settings', 'export function useSettingsStore() { return globalThis.__asrTestSettings }'],
  ['@/components/settings/onlineEngineStatus.mjs', `export * from ${JSON.stringify(onlineEngineStatusUrl)}`]
])

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === 'vue') {
      return { url: vueModuleUrl, shortCircuit: true }
    }
    const source = virtualModules.get(specifier)
    if (!source) {
      return nextResolve(specifier, context)
    }
    return {
      url: `data:text/javascript;base64,${Buffer.from(source).toString('base64')}`,
      shortCircuit: true
    }
  }
})

test('没保存凭据：未配置（警示色）', () => {
  assert.deepEqual(onlineEngineChip({ keySet: false }), { chip: '在线 · 未配置', tone: 'warn', loading: false })
  // 没凭据时旧结论不起作用
  assert.equal(onlineEngineChip({ keySet: false, check: { status: 'ok' } }).chip, '在线 · 未配置')
})

test('有凭据：按验证结论区分五种状态', () => {
  assert.equal(onlineEngineChip({ keySet: true }).chip, '在线 · 已配置')
  assert.deepEqual(onlineEngineChip({ keySet: true, check: { status: 'checking' } }), { chip: '在线 · 验证中', tone: 'accent', loading: true })
  assert.equal(onlineEngineChip({ keySet: true, check: { status: 'ok' } }).tone, 'ok')
  assert.deepEqual(onlineEngineChip({ keySet: true, check: { status: 'invalid' } }), { chip: '在线 · 验证失败', tone: 'err', loading: false })
  assert.equal(onlineEngineChip({ keySet: true, check: { status: 'unknown' } }).chip, '在线 · 未能验证')
})

test('豆包网页语音：在线但无需密钥，卡片直接显示可用', () => {
  assert.equal(isOnlineProvider('doubao_web_asr'), true)
  assert.equal(requiresCredential('doubao_web_asr'), false)
  assert.equal(requiresCredential('doubao_asr'), true)
  assert.deepEqual(
    onlineEngineChip({ keySet: false, requiresCredentials: false }),
    { chip: '在线 · 无需密钥', tone: 'ok', loading: false }
  )
})

test('提示条只在验证失败 / 没验成时出现', () => {
  assert.equal(credentialNote(null), null)
  assert.equal(credentialNote({ status: 'ok' }), null)
  assert.equal(credentialNote({ status: 'checking' }), null)
  assert.deepEqual(credentialNote({ status: 'invalid', message: '鉴权失败（401）' }), { tone: 'err', text: '鉴权失败（401）' })
  const unknown = credentialNote({ status: 'unknown', message: '连接豆包语音服务超时（10 秒）' })
  assert.equal(unknown.tone, 'warn')
  assert.match(unknown.text, /超时/)
  assert.match(unknown.text, /重新验证/)
})

test('保存后何时重新验证：换引擎、填新 Token、改 Resource ID / 接入点', () => {
  const saved = {
    asr_provider: 'doubao_asr',
    doubao_asr_resource_id: 'volc.seedasr.sauc.duration',
    doubao_asr_endpoint: 'wss://a',
    chatgpt_asr_endpoint: 'https://c'
  }
  const same = { ...saved }
  assert.equal(needsCredentialCheck(same, saved), false)
  assert.equal(needsCredentialCheck({ ...same, doubao_asr_api_key: 'new' }, saved), true)
  assert.equal(needsCredentialCheck({ ...same, doubao_asr_resource_id: 'volc.bigasr.sauc.duration' }, saved), true)
  assert.equal(needsCredentialCheck({ ...same, doubao_asr_endpoint: 'wss://b' }, saved), true)
  assert.equal(needsCredentialCheck({ ...same, asr_provider: 'chatgpt_asr' }, saved), true)
  assert.equal(needsCredentialCheck({ ...same, asr_provider: 'chatgpt_asr', chatgpt_asr_api_key: 't' }, { ...saved, asr_provider: 'chatgpt_asr' }), true)
  // DeepSeek：换引擎 / 填新 Key / 改端点都要重新验证
  assert.equal(needsCredentialCheck({ ...same, asr_provider: 'deepseek_asr' }, saved), true)
  const dsSaved = { ...saved, asr_provider: 'deepseek_asr', deepseek_asr_endpoint: 'https://api.deepseek.com/v1/tools/asr' }
  assert.equal(needsCredentialCheck({ ...dsSaved }, dsSaved), false)
  assert.equal(needsCredentialCheck({ ...dsSaved, deepseek_asr_api_key: 'sk-new' }, dsSaved), true)
  assert.equal(needsCredentialCheck({ ...dsSaved, deepseek_asr_endpoint: 'https://proxy.example/asr' }, dsSaved), true)
  // 百炼 Qwen 4：换引擎 / 填新 Key / 改地域或业务空间都要重新验证
  const qwenSaved = { ...saved, asr_provider: 'qwen4_asr', qwen4_asr_region: 'cn-beijing', qwen4_asr_workspace_id: 'ws-a' }
  assert.equal(needsCredentialCheck({ ...same, asr_provider: 'qwen4_asr' }, saved), true)
  assert.equal(needsCredentialCheck({ ...qwenSaved }, qwenSaved), false)
  assert.equal(needsCredentialCheck({ ...qwenSaved, qwen4_asr_api_key: 'sk-new' }, qwenSaved), true)
  assert.equal(needsCredentialCheck({ ...qwenSaved, qwen4_asr_region: 'ap-southeast-1' }, qwenSaved), true)
  assert.equal(needsCredentialCheck({ ...qwenSaved, qwen4_asr_workspace_id: 'ws-b' }, qwenSaved), true)
  // 本地引擎不需要验证凭据
  assert.equal(needsCredentialCheck({ ...same, asr_provider: 'whisper' }, saved), false)
  // 豆包网页语音无需凭据，换到它或改超时都不触发验证
  assert.equal(needsCredentialCheck({ ...same, asr_provider: 'doubao_web_asr' }, saved), false)
  assert.equal(needsCredentialCheck({
    ...same,
    asr_provider: 'doubao_web_asr',
    doubao_web_timeout_seconds: 60
  }, { ...saved, asr_provider: 'doubao_web_asr' }), false)
  assert.equal(isOnlineProvider('qwen_asr'), false)
  assert.equal(isOnlineProvider('deepseek_asr'), true)
  assert.equal(isOnlineProvider(WETYPE_PROVIDER), true)
  assert.equal(isWetypeProvider(WETYPE_PROVIDER), true)
  assert.equal(requiresCredential(WETYPE_PROVIDER), false)
})

test('微信输入法语音：非 Windows 禁用，Windows 按本机检测结论展示', () => {
  assert.deepEqual(wetypeEngineChip({ platform: 'darwin' }), { chip: '仅 Windows', tone: 'neutral', loading: false })
  assert.deepEqual(wetypeEngineChip({ platform: 'win32', check: { status: 'checking' } }), {
    chip: '检测中',
    tone: 'accent',
    loading: true
  })
  assert.equal(wetypeEngineChip({ platform: 'win32', check: { status: 'ok' } }).chip, '可用')
  assert.equal(wetypeEngineChip({ platform: 'win32', check: { status: 'invalid' } }).chip, '未就绪')
  assert.equal(wetypeEngineChip({ platform: 'win32' }).chip, '本机注入')
})

test('微信输入法语音：换引擎或改 PID / 超时后重新检测', () => {
  const saved = {
    asr_provider: WETYPE_PROVIDER,
    wetype_asr_pid: 0,
    wetype_asr_timeout_seconds: 60
  }
  assert.equal(needsCredentialCheck(saved, saved), false)
  assert.equal(needsCredentialCheck({ ...saved, wetype_asr_pid: 1234 }, saved), true)
  assert.equal(needsCredentialCheck({ ...saved, wetype_asr_timeout_seconds: 120 }, saved), true)
  assert.equal(needsCredentialCheck(saved, { ...saved, asr_provider: 'deepseek_asr' }), true)
})

test('微信输入法语音：verify 发起本机探活并更新检测状态', async () => {
  const checkedProviders = []
  let runtimeRefreshCount = 0
  globalThis.__asrTestApi = {
    getAsrCredentialCheck: async () => assert.fail('verify 不应读取旧结论'),
    checkAsrCredential: async (provider) => {
      checkedProviders.push(provider)
      return { check: { provider, status: 'ok', message: '' } }
    }
  }
  globalThis.__asrTestSettings = {
    loadRuntimeStatus: async () => {
      runtimeRefreshCount += 1
    }
  }

  const { useAsrCredentialCheck } = await import(`${credentialHookUrl}#wetype-verify`)
  const credential = useAsrCredentialCheck()
  const task = credential.verify(WETYPE_PROVIDER)

  assert.equal(credential.checks[WETYPE_PROVIDER].status, 'checking')
  await task
  assert.deepEqual(checkedProviders, [WETYPE_PROVIDER])
  assert.equal(credential.checks[WETYPE_PROVIDER].status, 'ok')
  assert.equal(runtimeRefreshCount, 1)
})
