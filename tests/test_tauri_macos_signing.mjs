import assert from 'node:assert/strict'

import { MAC_SIGNING_CERT_NAME, macSigningIdentity, parseSigningIdentity } from '../scripts/run-tauri.mjs'

// `security find-identity -p codesigning` 的真实输出形态：自签名证书带 NOT_TRUSTED，并会在两段里各出现一次
const output = `
Policy: Code Signing
  Matching identities
  1) 2ED8541B8B3F757E598A554C3C1CC4C936EFF47F "Apple Development: someone@example.com (8U7ACAN959)"
  2) c73bd86bdc2b530fa85d0f2af032c7df9c5893a4 "${MAC_SIGNING_CERT_NAME}" (CSSMERR_TP_NOT_TRUSTED)
     2 identities found

  Valid identities only
  1) 2ED8541B8B3F757E598A554C3C1CC4C936EFF47F "Apple Development: someone@example.com (8U7ACAN959)"
     1 valid identities found
`

// 按证书名精确匹配，返回大写 SHA-1；未受信任也照样返回
assert.equal(parseSigningIdentity(output), 'C73BD86BDC2B530FA85D0F2AF032C7DF9C5893A4')
// 别的证书名不会误中（包括名字是它前缀 / 包含它的情况）
assert.equal(parseSigningIdentity(output, 'ATT Self-Signed'), null)
assert.equal(parseSigningIdentity('  1) C73BD86BDC2B530FA85D0F2AF032C7DF9C5893A4 "ATT Self-Signed Code Signing 2"'), null)
assert.equal(parseSigningIdentity(''), null)
assert.equal(parseSigningIdentity(undefined), null)

const found = () => 'C73BD86BDC2B530FA85D0F2AF032C7DF9C5893A4'
const notFound = () => null
const mustNotLookup = () => assert.fail('不应读钥匙串')

// macOS build：钥匙串里找到就用它，找不到返回 null（保持 ad-hoc，由调用方提示）
assert.equal(macSigningIdentity('build', {}, 'darwin', found), 'C73BD86BDC2B530FA85D0F2AF032C7DF9C5893A4')
assert.equal(macSigningIdentity('build', {}, 'darwin', notFound), null)

// 已显式指定签名身份（CI 导入证书后设置）或走 Tauri 的 APPLE_CERTIFICATE 导入：不覆盖、不读钥匙串
assert.equal(macSigningIdentity('build', { APPLE_SIGNING_IDENTITY: 'ABC' }, 'darwin', mustNotLookup), null)
assert.equal(macSigningIdentity('build', { APPLE_CERTIFICATE: 'xxx' }, 'darwin', mustNotLookup), null)
// 空白值视为未设置
assert.equal(macSigningIdentity('build', { APPLE_SIGNING_IDENTITY: '  ' }, 'darwin', found), 'C73BD86BDC2B530FA85D0F2AF032C7DF9C5893A4')

// dev 不打包、其它平台不签名：都不读钥匙串
assert.equal(macSigningIdentity('dev', {}, 'darwin', mustNotLookup), null)
assert.equal(macSigningIdentity('build', {}, 'win32', mustNotLookup), null)
assert.equal(macSigningIdentity('build', {}, 'linux', mustNotLookup), null)

console.log('[tauri-macos-signing] 全部断言通过')
