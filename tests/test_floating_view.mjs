// 极简悬浮窗展示模型（src/components/floating/floatingView.mjs）单元测试。
// 覆盖：各相位对应的印章、「轉」沿用上一句（保持正文色）、结果态收起时机、尾部截取、印章字竖直校正、声纹门限、未确认文字、
// 出字动效（对齐已上屏的字、吐字节拍、整行左移逼近）、新会话判定。
import test from 'node:test'
import assert from 'node:assert/strict'

import {
  FAILURE_HOLD_MS,
  NOTICE_HOLD_MS,
  PACE_CPS,
  PACE_MAX_LAG_S,
  SUCCESS_HOLD_MS,
  TAIL_CHARS,
  WAVE_HOLD_MS,
  WAVE_SHOW_LEVEL,
  deriveFloatingView,
  glideToward,
  nextVoiceState,
  paceStep,
  reconcileLine,
  tailWithPending,
  sealGlyphNudge,
  startsNewSession,
  tailText
} from '../src/components/floating/floatingView.mjs'

test('录音中：聽；没说话时没有文字，单段模式始终没有文字', () => {
  const quiet = deriveFloatingView({ phase: 'recording', mode: 'streaming', text: '' })
  assert.equal(quiet.glyph, '聽')
  assert.equal(quiet.text, '')
  assert.equal(quiet.cancellable, true)

  const speaking = deriveFloatingView({ phase: 'recording', mode: 'multi', text: '明天下午三点开会' })
  assert.equal(speaking.text, '明天下午三点开会')

  assert.equal(deriveFloatingView({ phase: 'recording', mode: 'single', text: '不该显示' }).text, '')
})

test('识别与优化：轉；沿用上一句撑住胶囊（不变淡），优化稿不回填', () => {
  const session = { previousText: '嗯明天下午三点开会' }
  const transcribing = deriveFloatingView({ phase: 'transcribing' }, session)
  assert.equal(transcribing.glyph, '轉')
  assert.equal(transcribing.busy, true)
  assert.equal(transcribing.text, '嗯明天下午三点开会')
  assert.ok(!('dim' in transcribing), '「轉」沿用的识别稿保持正文色，不再变淡')

  const waiting = deriveFloatingView({ phase: 'optimizing', text: '' }, session)
  assert.equal(waiting.text, '嗯明天下午三点开会', '优化中仍沿用上一句')

  const optimizing = deriveFloatingView({ phase: 'optimizing', text: '明天下午三点开会。' }, session)
  assert.equal(optimizing.text, '嗯明天下午三点开会', '优化稿即使带过来也不显示')

  const single = deriveFloatingView({ phase: 'transcribing' })
  assert.equal(single.text, '', '单段模式没有上一句：只剩印章与处理点')
})

test('结果态：成 / 敗 只剩印章，按各自时长收起', () => {
  const success = deriveFloatingView({ phase: 'complete', text: '优化文', ok: true })
  assert.equal(success.glyph, '成')
  assert.equal(success.active, false)
  assert.equal(success.text, '')
  assert.equal(success.hideAfterMs, SUCCESS_HOLD_MS)

  assert.equal(deriveFloatingView({ phase: 'complete', text: '旧载荷' }).glyph, '成', '缺 ok 字段按成功处理')

  const empty = deriveFloatingView({ phase: 'complete', text: '没有识别到语音内容', ok: false })
  assert.equal(empty.glyph, '敗')
  assert.equal(empty.detail, '没有识别到语音内容')
  assert.equal(empty.hideAfterMs, FAILURE_HOLD_MS)

  const error = deriveFloatingView({ phase: 'error', text: '鉴权失败' })
  assert.equal(error.glyph, '敗')
  assert.equal(error.cancellable, false)
})

test('没听到人声：敗 + 检查麦克风提示，不沿用识别出的杂音', () => {
  // 后端（recording.rs no_voice_state → floating.rs）把这种收尾映射成 ok:false、text 为提示
  const session = { previousText: 'Clean.' }
  const view = deriveFloatingView({ phase: 'complete', text: '没有听到声音，检查麦克风', ok: false }, session)
  assert.equal(view.glyph, '敗')
  assert.equal(view.active, false)
  assert.equal(view.detail, '没有听到声音，检查麦克风')
  assert.equal(view.text, '', '识别出的杂音不再显示')
  assert.equal(view.hideAfterMs, FAILURE_HOLD_MS)
})

test('切换优化预设：空闲时「潤」+ 预设名，停留片刻收起；不可取消', () => {
  const notice = deriveFloatingView({ phase: 'notice', text: '程序员模式' })
  assert.equal(notice.glyph, '潤')
  assert.equal(notice.seal, 'preset')
  assert.equal(notice.active, false)
  assert.equal(notice.notice, '程序员模式')
  assert.equal(notice.text, '', '不走出字通道')
  assert.equal(notice.cancellable, false)
  assert.equal(notice.hideAfterMs, NOTICE_HOLD_MS)
  // 之后按下录音：提示不算进行中的会话，新录音照常从头开始
  assert.ok(startsNewSession({ wasActive: notice.active, prevSeal: notice.seal, next: deriveFloatingView({ phase: 'recording', mode: 'streaming' }) }))
})

test('未知相位回到待命：錄、不自动隐藏', () => {
  const idle = deriveFloatingView({})
  assert.equal(idle.glyph, '錄')
  assert.equal(idle.active, false)
  assert.equal(idle.hideAfterMs, null)
})

test('尾部截取折叠空白、只留末尾', () => {
  assert.equal(tailText('  第一行\n\n第二行  '), '第一行 第二行')
  assert.equal(tailText('一二三四五', 3), '三四五')
  assert.equal(Array.from(tailText('字'.repeat(200))).length, TAIL_CHARS)
})

test('印章字校正：量出偏下多少就上移多少，并以暗边之上的受光面为中心', () => {
  // Songti TC 22px 实测：字体上伸 23 / 下伸 7，「聽」墨迹上 16.85 / 下 3.96 → 墨迹中心比印章中心低约 1.55px
  assert.equal(sealGlyphNudge({ fontAscent: 23, fontDescent: 7, inkAscent: 16.85, inkDescent: 3.96 }), -2.5)
  // 字体本身居中（PingFang 类）：只扣暗边的 1px
  assert.equal(sealGlyphNudge({ fontAscent: 11, fontDescent: 11, inkAscent: 10, inkDescent: 10 }), -1)
  // 量不到度量：同样只扣暗边
  assert.equal(sealGlyphNudge({}), -1)
})

test('声纹能响应轻声说话，停顿后再次轻声也能唤醒', () => {
  // 后端用 RMS × 6 上报音量，模拟约 -40 dBFS 的底噪和 -36 dBFS 的轻声。
  const level = (db) => 6 * 10 ** (db / 20)
  let voice = nextVoiceState()
  for (const start of [0, 1200]) {
    voice = nextVoiceState(voice, level(-40), start)
    assert.equal(voice.loud, false)
    voice = nextVoiceState(voice, level(-36), start + 40)
    assert.equal(voice.loud, true)
    voice = nextVoiceState(voice, level(-40), start + 40 + WAVE_HOLD_MS)
    assert.equal(voice.loud, false)
  }
})

test('声纹门限：底噪不触发，过门限立即出现，停顿片刻内保持，安静够久才收起', () => {
  let voice = nextVoiceState()
  assert.equal(voice.loud, false)

  // -40 dBFS 左右的底噪（level ≈ 0.06）不算说话
  voice = nextVoiceState(voice, 0.06, 0)
  assert.equal(voice.loud, false)

  voice = nextVoiceState(voice, WAVE_SHOW_LEVEL, 100)
  assert.equal(voice.loud, true)

  // 字与字之间的停顿：门限下但没超过保持时长，声纹不收
  voice = nextVoiceState(voice, 0.02, 100 + WAVE_HOLD_MS - 1)
  assert.equal(voice.loud, true)

  voice = nextVoiceState(voice, 0.02, 100 + WAVE_HOLD_MS)
  assert.equal(voice.loud, false)

  // 安静后再次说话立即恢复
  assert.equal(nextVoiceState(voice, 0.5, 5000).loud, true)
})

test('进入优化：转写原文作为草稿显示到结束', () => {
  const session = { previousText: '明天下午三点开' }
  const begin = deriveFloatingView({ phase: 'optimizing', text: '', draft: '明天下午三点开会' }, session)
  assert.equal(begin.glyph, '轉')
  assert.equal(begin.text, '明天下午三点开会', '草稿比上一句中间结果更新，优先显示')
})

test('流式未确认文字：末尾那截单独标出，截取后仍是全文的后缀', () => {
  assert.deepEqual(tailWithPending('你好世界', 2), { text: '你好世界', pending: '世界' })
  assert.deepEqual(tailWithPending('你好世界', 0), { text: '你好世界', pending: '' })
  assert.deepEqual(tailWithPending('你好世界', 99), { text: '你好世界', pending: '你好世界' }, '字数越界按全部未确认')

  // 截取末尾：未确认部分落在截取范围内保持原样，比截取范围还长则整行都算未确认
  assert.deepEqual(tailWithPending('一二三四五六七八九十', 3, 5), { text: '六七八九十', pending: '八九十' })
  assert.deepEqual(tailWithPending('一二三四五六七八九十', 8, 5), { text: '六七八九十', pending: '六七八九十' })

  const streaming = deriveFloatingView({ phase: 'recording', mode: 'streaming', text: '明天下午三点开会', pending: 2 })
  assert.equal(streaming.text, '明天下午三点开会')
  assert.equal(streaming.pending, '开会')

  assert.equal(deriveFloatingView({ phase: 'recording', mode: 'multi', text: '分段定稿' }).pending, '', '多段结果都是定稿')
  assert.equal(deriveFloatingView({ phase: 'transcribing' }, { previousText: '明天下午三点开会' }).pending, '', '「轉」不再区分未确认的那截')
})

test('出字对齐：追加保留全部、回改换掉末尾、裁头只去开头', () => {
  const chars = (t) => Array.from(t)
  assert.deepEqual(reconcileLine(chars('今天下午'), chars('今天下午三点')), { drop: 0, keep: 4, tail: 0, end: 4 }, '末尾追加')
  assert.deepEqual(reconcileLine(chars('我们在山楼'), chars('我们在三楼会议室')), { drop: 0, keep: 3, tail: 0, end: 5 }, '回改「山楼」：单字巧合不算末尾重合，原位换掉')
  assert.deepEqual(reconcileLine(chars('一二三四五'), chars('三四五六七')), { drop: 2, keep: 3, tail: 0, end: 3 }, 'tailText 裁掉开头')
  assert.deepEqual(reconcileLine(chars('天天天'), chars('天天天天')), { drop: 0, keep: 3, tail: 0, end: 3 }, '重复字取最小裁头')
  assert.deepEqual(reconcileLine(chars('你好世界'), chars('你好')), { drop: 0, keep: 2, tail: 0, end: 2 }, '末尾被删')
  assert.deepEqual(reconcileLine(chars('甲乙'), chars('丙丁')), { drop: 0, keep: 0, tail: 0, end: 2 }, '完全对不上：原位整段换掉，不清空')
  assert.deepEqual(reconcileLine([], chars('新')), { drop: 0, keep: 0, tail: 0, end: 0 })
})

// 回改后屏上的字：保留的前后两段 + 换上的中段，应恰好是 target 的前 end 个字
function applyReconcile(shown, target) {
  const { drop, keep, tail, end } = reconcileLine(shown, target)
  const next = [...shown.slice(drop, drop + keep), ...target.slice(keep, end - tail), ...shown.slice(shown.length - tail)]
  assert.deepEqual(next, target.slice(0, end), '对齐结果必须是 target 的前缀')
  return { drop, keep, tail, end }
}

test('出字对齐：中段回改只换中间，回改点之后的字原样保留（不整行重打）', () => {
  const chars = (t) => Array.from(t)

  // 正在说的长句，服务端改了句首的词
  const longShown = chars('今天下午我们在山楼会议室讨论一下这个季度的产品规划和接下来的排期安排')
  const longTarget = chars('今天下午我们在三楼会议室讨论一下这个季度的产品规划和接下来的排期安排吧')
  assert.deepEqual(applyReconcile(longShown, longTarget), { drop: 0, keep: 7, tail: 26, end: 34 }, '只换「山」一个字，末尾「吧」交给节拍器')

  // 定稿时 ITN / 标点改写：字数变了，回改点之后的字照样对得上
  const itn = applyReconcile(
    chars('我们一共有一百二十个用户反馈了这个问题然后我们需要尽快的去处理它'),
    chars('我们一共有120个用户反馈了这个问题，然后我们需要尽快地去处理它。')
  )
  assert.equal(itn.tail, 4, '「去处理它」保留')
  assert.ok(itn.keep + itn.tail >= 9, '前后两段都保留')

  // 句首单字回改：前缀一个都对不上，也不整行清空
  const head = applyReconcile(chars('他说我们明天去公园然后我们一起吃饭我们再回家休息'), chars('她说我们明天去公园然后我们一起吃饭我们再回家休息吧'))
  assert.deepEqual(head, { drop: 0, keep: 0, tail: 23, end: 24 }, '只换「他」，末尾「吧」交给节拍器')

  // 超过 TAIL_CHARS 后既裁头、又在中间回改
  const prefix = '前面已经说了很多内容'.repeat(6)
  const before = Array.from(tailText(prefix + '这一句话里面有一个词识别错了后面还在继续说很多很多的内容'))
  const after = Array.from(tailText(prefix + '这一句话里面有一个字识别错了，后面还在继续说很多很多的内容呀'))
  const trimmed = applyReconcile(before, after)
  assert.equal(trimmed.drop, 2, '裁掉开头两个字')
  assert.equal(trimmed.tail, 14, '「后面还在继续说很多很多的内容」保留')
  assert.equal(trimmed.end, after.length - 1, '只剩「呀」交给节拍器')

  // 已上屏的字落后于识别结果（节拍器还没放完）时回改：只对齐已上屏的那截
  const lagging = applyReconcile(chars('我们在山楼会议'), chars('我们在三楼会议室讨论一下'))
  assert.deepEqual(lagging, { drop: 0, keep: 3, tail: 3, end: 7 })
})

test('吐字节拍：平时匀速，积压多时加速，落后不超过上限', () => {
  // 平时 16 字/秒：一帧 16ms 攒不够一个字，攒满后放一个
  let step = paceStep(0, 16, 3)
  assert.equal(step.emit, 0)
  let budget = 0
  let emitted = 0
  for (let t = 0; t < 1000; t += 16) {
    step = paceStep(budget, 16, 100)
    budget = step.budget
    emitted += step.emit
  }
  assert.ok(emitted >= 100 * 0.9, `积压 100 字时一秒内应基本放完，实际 ${emitted}`)

  // 一次到 3 个字：按 PACE_CPS 放，约 3/16 秒放完而不是一下全出
  step = paceStep(0, 1000 / PACE_CPS, 3)
  assert.equal(step.emit, 1)
  assert.equal(paceStep(0.9, 1000 / PACE_CPS, 1).emit, 1, '不超过积压数')
  assert.deepEqual(paceStep(0.7, 16, 0), { emit: 0, budget: 0 }, '没有积压时清零')
  assert.ok(PACE_MAX_LAG_S <= 0.5)
})

test('整行左移：向目标逼近、足够近时落定', () => {
  const half = glideToward(0, 100, 110 * Math.LN2)
  assert.ok(Math.abs(half - 50) < 0.01, '一个半衰期走一半')
  assert.equal(glideToward(99.9, 100, 16), 100, '差距很小直接落定')
  assert.equal(glideToward(40, 40, 16), 40)
})

test('新会话判定：从收起进入工作态，或流式在「轉」时直接开始下一段', () => {
  const listening = deriveFloatingView({ phase: 'recording', mode: 'streaming', text: '' })
  const converting = deriveFloatingView({ phase: 'optimizing', mode: 'streaming', draft: '上一段' })
  const success = deriveFloatingView({ phase: 'complete', ok: true })

  assert.equal(startsNewSession({ wasActive: false, prevSeal: 'idle', next: listening }), true, '从待命开始')
  assert.equal(startsNewSession({ wasActive: false, prevSeal: 'success', next: listening }), true, '结果态停留中又按下')
  assert.equal(startsNewSession({ wasActive: true, prevSeal: 'converting', next: listening }), true, '上一段优化转入后台')
  assert.equal(startsNewSession({ wasActive: true, prevSeal: 'converting', next: listening, continued: true }), false, '收尾中又按下：接着上一截录')
  assert.equal(startsNewSession({ wasActive: true, prevSeal: 'listening', next: listening }), false, '录音中的中间结果')
  assert.equal(startsNewSession({ wasActive: true, prevSeal: 'listening', next: converting }), false, '松开进入轉')
  assert.equal(startsNewSession({ wasActive: true, prevSeal: 'converting', next: success }), false, '结果态不是会话开头')
})

test('摇动唤出：錄一枚、不能取消、到点自动收起；点了之后在同一枚胶囊上开始录音', () => {
  const summon = deriveFloatingView({ phase: 'summon', hold_ms: 3000 })
  assert.equal(summon.glyph, '錄')
  assert.equal(summon.active, true)
  assert.equal(summon.text, '')
  assert.equal(summon.cancellable, false)
  assert.equal(summon.hideAfterMs, 3000)
  assert.equal(deriveFloatingView({ phase: 'summon', hold_ms: 8000 }).hideAfterMs, 8000, '时长跟着设置走')

  const listening = deriveFloatingView({ phase: 'recording', mode: 'streaming' })
  assert.equal(startsNewSession({ wasActive: false, prevSeal: 'idle', next: summon }), true, '唤出重放入场动效')
  assert.equal(startsNewSession({ wasActive: true, prevSeal: 'summon', next: listening }), false, '原地变成聽，不重建胶囊')
})
