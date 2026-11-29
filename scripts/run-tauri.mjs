#!/usr/bin/env node
// Tauri 启动入口：决定是否给构建追加 `--features cuda[,cuda-cudnn]`。
//
// 默认策略（无需命令行开关）：
// - Windows / Linux：**检测到 CUDA Toolkit（CUDA_PATH / CUDA_HOME）就默认启用 CUDA 构建**，
//   运行时再由设置页「运行设备」在 CPU / GPU 间切换；机器没有 GPU / cuBLAS 时预检后自动回退 CPU + int8。
//   没有 CUDA Toolkit 的构建机自动保持 CPU，不会因为默认 CUDA 而编不过。
// - macOS：始终不启用 CUDA（本地 Whisper 走 Accelerate）。
// - 显式覆盖：ATT_CUDA=1 强制启用；ATT_CUDA=0 / ATT_CPU=1 强制关闭；ATT_CUDNN=1 或 ATT_CUDA=cudnn 追加 cuDNN。
//
// feature 定义见 src-tauri/Cargo.toml → att-core → att-whisper。
//
// macOS 打包签名：没设 APPLE_SIGNING_IDENTITY 时，到钥匙串里按证书名找
// scripts/macos-signing-cert.sh 生成的自签名证书，找到就用它的 SHA-1 签名，
// 保证 designated requirement 不随构建变化（否则麦克风 / 输入监控 / 辅助功能授权每次都失效）。

import { execFileSync, spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import path from 'node:path'
import process from 'node:process'
import { fileURLToPath } from 'node:url'

const scriptDir = path.dirname(fileURLToPath(import.meta.url))
const repoRoot = path.resolve(scriptDir, '..')
const tauriCli = path.join(repoRoot, 'node_modules', '@tauri-apps', 'cli', 'tauri.js')

const TRUTHY = new Set(['1', 'true', 'on', 'yes'])
const FALSY = new Set(['0', 'false', 'off', 'no'])

function envFlag(value) {
  return TRUTHY.has(String(value ?? '').trim().toLowerCase())
}

/** 是否检测到 CUDA Toolkit（决定“默认是否启用 CUDA 构建”）。 */
export function cudaToolkitAvailable(env = process.env) {
  return Boolean(String(env.CUDA_PATH ?? '').trim() || String(env.CUDA_HOME ?? '').trim())
}

/**
 * 是否启用 CUDA 构建。
 * 顺序：macOS 否 → ATT_CUDA 真值强制是 → ATT_CUDA=0/off 或 ATT_CPU=1 强制否 → 检测到 CUDA Toolkit 则默认是。
 */
export function cudaRequested(env = process.env, platform = process.platform) {
  if (platform === 'darwin') return false
  const raw = String(env.ATT_CUDA ?? '').trim().toLowerCase()
  if (envFlag(raw) || raw === 'cudnn') return true
  if (envFlag(env.ATT_CPU) || FALSY.has(raw)) return false
  return cudaToolkitAvailable(env)
}

/** ATT_CUDNN=1/true/on/yes（或 ATT_CUDA=cudnn）时在 CUDA 之上追加 cuDNN。 */
export function cudnnRequested(env = process.env) {
  return envFlag(env.ATT_CUDNN) || String(env.ATT_CUDA ?? '').trim().toLowerCase() === 'cudnn'
}

/** 按上面的策略给 tauri 参数追加 `--features`；不需要时原样返回。 */
export function withCudaFeatures(args, env = process.env, platform = process.platform) {
  const features = []
  if (cudaRequested(env, platform)) {
    features.push('cuda')
  }
  if (cudnnRequested(env)) {
    features.push('cuda-cudnn')
  }
  return features.length > 0 ? [...args, '--features', features.join(',')] : [...args]
}

/** 与 scripts/macos-signing-cert.sh 的 CERT_NAME 保持一致。 */
export const MAC_SIGNING_CERT_NAME = 'ATT Self-Signed Code Signing'

/**
 * 从 `security find-identity -p codesigning` 的输出里取指定证书名的 SHA-1。
 * 自签名证书会带 `(CSSMERR_TP_NOT_TRUSTED)` 后缀，codesign 照样能用，这里不过滤。
 */
export function parseSigningIdentity(output, name = MAC_SIGNING_CERT_NAME) {
  for (const line of String(output ?? '').split('\n')) {
    const match = line.match(/^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"([^"]*)"/)
    if (match && match[2] === name) return match[1].toUpperCase()
  }
  return null
}

/**
 * macOS 打包时要用的签名身份：已设 APPLE_SIGNING_IDENTITY 就交给 Tauri 自己处理（返回 null 表示不改环境）；
 * 否则用 lookup()（默认读钥匙串）找自签名证书。非 macOS 或非 build 命令不签名。
 */
export function macSigningIdentity(command, env = process.env, platform = process.platform, lookup = lookupKeychainIdentity) {
  if (platform !== 'darwin' || command !== 'build') return null
  if (String(env.APPLE_SIGNING_IDENTITY ?? '').trim() || env.APPLE_CERTIFICATE) return null
  return lookup()
}

function lookupKeychainIdentity() {
  try {
    const output = execFileSync('security', ['find-identity', '-p', 'codesigning'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore']
    })
    return parseSigningIdentity(output)
  } catch {
    return null
  }
}

function main(argv) {
  const [command, ...rest] = argv
  if (!command) {
    console.error('用法：node scripts/run-tauri.mjs <dev|build> [tauri 参数…]')
    process.exit(1)
  }
  if ((cudaRequested() || cudnnRequested()) && process.platform === 'darwin') {
    console.error('CUDA 构建仅支持 Windows / Linux；macOS 本地 Whisper 固定走 Accelerate。')
    process.exit(1)
  }
  if (!existsSync(tauriCli)) {
    console.error(`找不到 Tauri CLI：${tauriCli}，请先执行 npm install`)
    process.exit(1)
  }
  // 只对 dev / build 追加 feature，其它子命令原样透传
  const args = command === 'dev' || command === 'build' ? withCudaFeatures([command, ...rest]) : [command, ...rest]
  const env = { ...process.env }
  const identity = macSigningIdentity(command, env)
  if (identity) {
    console.log(`macOS 签名：使用自签名证书「${MAC_SIGNING_CERT_NAME}」（${identity}）`)
    env.APPLE_SIGNING_IDENTITY = identity
  } else if (process.platform === 'darwin' && command === 'build' && !env.APPLE_SIGNING_IDENTITY && !env.APPLE_CERTIFICATE) {
    console.warn(
      `macOS 签名：钥匙串里没有「${MAC_SIGNING_CERT_NAME}」，安装包只有 ad-hoc 签名，` +
        '每次重编都要重新授予麦克风 / 输入监控 / 辅助功能权限。先执行 scripts/macos-signing-cert.sh create'
    )
  }
  const result = spawnSync(process.execPath, [tauriCli, ...args], {
    cwd: repoRoot,
    stdio: 'inherit',
    env
  })
  if (result.error) {
    console.error(`启动 Tauri CLI 失败：${result.error.message}`)
    process.exit(1)
  }
  process.exit(result.status ?? 1)
}

const invokedDirectly = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)
if (invokedDirectly) {
  main(process.argv.slice(2))
}
