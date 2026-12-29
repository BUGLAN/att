// 一次打开对应一个实例。仅保留本窗口的材料与问答，关窗时中止并丢弃。
export function createAssistantState(session) {
  return {
    id: session.id,
    text: session.text || '',
    materials: [...(session.materials || [])],
    turns: session.preview ? [{
      question: session.preview.instruction, text: session.preview.result, sources: [],
      status: 'done', skillName: '', skillId: ''
    }] : [],
    busy: '',
    error: null,
    feedback: '',
    canReplace: Boolean(session.can_replace && session.text),
    canInsert: Boolean(session.can_insert)
  }
}

const leadingBoundary = /^[\s，。！？、；：,.!?:;]+/u

export function availableSkills(skills, state) {
  const sources = state.materials.map(item => item.source === 'text' ? 'session' : item.source)
  if (state.text) sources.push('selection')
  if (!sources.length) sources.push('session')
  return skills.filter(skill => skill.enabled && sources.every(source => skill.inputs.includes(source)))
}

// 仅把开头完整的名称或唤起词视作指令；嵌在句子里的词交给后端判断，不触发自动写回。
export function matchSkill(skills, input) {
  // 保留完整历史查询指令，让后端判断是否授权、是否需要询问范围。
  if (/录音|转写记录|转录记录|剪贴板历史|剪贴板记录|历史剪贴板|剪贴板[里中]之前/u.test(input)) return null
  const text = input.trim().replace(leadingBoundary, '')
  const matches = skills.filter(skill => skill.enabled)
    .flatMap(skill => [skill.name, ...(skill.keywords || [])].map(word => ({ skill, word: word.trim() })))
    .filter(({ word }) => word && text.toLowerCase().startsWith(word.toLowerCase()) &&
      (word.length === text.length || leadingBoundary.test(text.slice(word.length))))
    .sort((a, b) => b.word.length - a.word.length)
  if (!matches.length) return null
  const { skill, word } = matches[0]
  if (matches.some(item => item.word.length === word.length && item.skill.id !== skill.id)) return null
  return { skill, instruction: text.slice(word.length).replace(leadingBoundary, '') }
}

export function requestsClipboard(instruction) {
  return /(?:当前|现在)的?剪[贴切]板(?!历史|记录)|刚(?:才)?(?:复制|拷贝)的/u.test(instruction) &&
    !/(?:不|别|无需|禁止|勿|如何|怎么|清空|删除|举例|示例|解释|避免).{0,12}(?:剪[贴切]板|复制|拷贝)/u.test(instruction)
}

export function assistantRequest(state, { skill, instruction, modelId, agent }) {
  const history = state.turns.filter(turn => turn.status === 'done')
    .map(turn => ({ question: turn.question, answer: turn.text }))
  return {
    mode: agent ? 'agent' : skill ? 'skill' : history.length ? 'chat' : 'auto',
    skill_id: skill?.id || '',
    text: state.text,
    instruction,
    model_id: modelId || null,
    materials: state.materials.map(({ source, id, label, text }) => ({ source, id, label, text })),
    history
  }
}

const results = { copy: '已复制', replace: '已替换', insert: '已插入' }

export function createAssistantController(state, { stream, output }) {
  let current = null

  function stop() {
    current?.abort()
    current = null
    const last = state.turns.at(-1)
    if (last?.status === 'streaming') last.status = 'stopped'
    state.busy = ''
  }

  async function write(action) {
    const last = state.turns.at(-1)
    if (state.busy || last?.status !== 'done' || !last.text.trim() || !Object.hasOwn(results, action)) return
    if ((action === 'replace' && !state.canReplace) || (action === 'insert' && !state.canInsert)) {
      state.feedback = '原位置不可用，已保留预览'
      return
    }
    state.error = null
    state.busy = '正在输出…'
    state.feedback = ''
    try {
      await output(state.id, action, last.text)
      state.feedback = results[action]
      if (action !== 'copy') {
        state.canReplace = false
        state.canInsert = false
      }
    } catch (error) {
      const reason = error?.message || (typeof error === 'string' ? error : '')
      state.error = { message: (reason || (action === 'copy' ? '复制失败' : '写回失败')) + '，已保留预览' }
    } finally {
      state.busy = ''
    }
  }

  async function send(options) {
    if (state.busy) return
    const body = assistantRequest(state, options)
    const { skill, instruction } = options
    const controller = new AbortController()
    current = controller
    state.turns.push({
      question: [skill?.name, instruction].filter(Boolean).join(' · ') || '处理材料',
      text: '',
      skillName: skill?.name || '',
      skillId: skill?.id || '',
      sources: [],
      status: 'streaming'
    })
    const turn = state.turns.at(-1)
    state.error = null
    state.feedback = ''
    state.busy = '正在处理…'
    let done = false
    let failure = null
    let changedSkill = false
    try {
      await stream(body, {
        signal: controller.signal,
        onEvent(event) {
          if (current !== controller || done || failure) return
          switch (event.type) {
            case 'delta':
              turn.text += event.text
              state.busy = '正在生成…'
              break
            case 'skill':
              turn.skillName = event.name
              turn.skillId = event.skill_id
              if (event.skill_id !== skill?.id) changedSkill = true
              break
            case 'status':
              if (event.source && !turn.sources.includes(event.source)) turn.sources.push(event.source)
              state.busy = event.text || '正在处理…'
              break
            case 'done':
              done = true
              break
            case 'error':
              failure = { code: event.code, message: event.error || '生成失败' }
          }
        }
      })
      if (!failure && (!done || !turn.text.trim())) failure = { message: done ? '没有返回内容' : '连接中断，内容不完整' }
    } catch (error) {
      failure = { message: error?.message || '请求失败，请重试' }
    }
    if (current !== controller) return
    current = null
    state.busy = ''
    state.error = failure
    turn.status = failure ? 'error' : 'done'

    // 自动调度、组合材料、追问和重试始终留在窗口。显式的单次技能也必须收到完整结果。
    if (!failure && skill && !changedSkill && body.mode === 'skill' &&
        !turn.sources.length && !body.history.length && body.materials.length + Number(Boolean(body.text)) <= 1 && !options.previewOnly) {
      await write(options.output || skill.output)
    }
  }

  return { send, stop, write }
}
