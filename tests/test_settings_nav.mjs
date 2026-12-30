// 设置页二级导航模型（src/components/settings/settingsNav.mjs）单元测试。
// 覆盖：分组顺序、未知页回落、搜索按标题/描述/关键词命中且去掉空分组。
import test from 'node:test'
import assert from 'node:assert/strict'

import {
  DEFAULT_SECTION_ID,
  SETTINGS_SECTIONS,
  buildNavGroups,
  findSection,
  resolveSectionId,
  sectionMatches
} from '../src/components/settings/settingsNav.mjs'

test('导航分组：四组按固定顺序，每页都归属某组且 id 唯一', () => {
  const groups = buildNavGroups()
  assert.deepEqual(groups.map((group) => group.label), ['通用', '语音识别', 'AI', '系统'])
  const ids = groups.flatMap((group) => group.items.map((item) => item.id))
  assert.equal(ids.length, SETTINGS_SECTIONS.length)
  assert.equal(new Set(ids).size, ids.length)
})

test('页面解析：未知 id 回落默认页', () => {
  assert.equal(resolveSectionId('hotkey'), 'hotkey')
  assert.equal(findSection('assistant').label, '落墨助手')
  assert.equal(findSection('translate').label, '划词助手')
  assert.equal(findSection('presets').label, '技能管理')
  assert.ok(sectionMatches(findSection('translate'), '划词翻译'))
  assert.ok(sectionMatches(findSection('assistant'), '自动查询'))
  assert.equal(resolveSectionId('nope'), DEFAULT_SECTION_ID)
  assert.equal(resolveSectionId(undefined), DEFAULT_SECTION_ID)
  assert.equal(findSection('nope'), null)
})

test('搜索：关键词大小写不敏感，只保留命中页并去掉空分组', () => {
  const groups = buildNavGroups('  Token ')
  // 识别引擎与「诊断 → 外部 API」都有令牌，系统组也要出现
  assert.deepEqual(groups.map((group) => group.label), ['语音识别', '系统'])
  assert.equal(groups[0].items[0].id, 'asr')

  const hotkey = buildNavGroups('热键')
  assert.equal(hotkey.length, 1)
  assert.equal(hotkey[0].items[0].id, 'hotkey')
  assert.deepEqual(buildNavGroups('语音指令').flatMap((group) => group.items.map((item) => item.id)), ['hotkey'])

  const clipboard = buildNavGroups('悬浮框')
  assert.deepEqual(clipboard.flatMap((group) => group.items.map((item) => item.id)), ['clipboard'])

  assert.deepEqual(buildNavGroups('划词').flatMap((group) => group.items.map((item) => item.id)), ['translate', 'diagnostics'])
  assert.ok(sectionMatches(findSection('translate'), '智能取词'))
  assert.ok(sectionMatches(findSection('translate'), '标准取词'))
  assert.ok(sectionMatches(findSection('translate'), '识别选中自动复制'))
  assert.ok(sectionMatches(findSection('diagnostics'), '划词检测'))

  const startup = buildNavGroups('开机自启')
  assert.deepEqual(startup.flatMap((group) => group.items.map((item) => item.id)), ['startup-window'])

  const systemIds = buildNavGroups().find((group) => group.label === '系统').items.map((item) => item.id)
  assert.deepEqual(systemIds, ['startup-window', 'permissions', 'diagnostics', 'about'])

  assert.deepEqual(buildNavGroups('完全不存在的设置'), [])
  assert.ok(sectionMatches(findSection('permissions'), '辅助功能'))
})
