// 模型输出的 Markdown → 语法树。只认解读和回答里会用到的写法，渲染走 Vue 节点（见 MarkdownView.js），
// 不生成 HTML 字符串：模型输出里的标签原样显示成文字，不会被执行。流式输出时写到一半的语法按普通文字显示。

const FENCE = /^\s*(```|~~~)\s*([\w+#.-]*)\s*$/
const HEADING = /^\s{0,3}(#{1,6})\s+(.+?)\s*#*\s*$/
const RULE = /^\s{0,3}([-*_])(?:\s*\1){2,}\s*$/
const ITEM = /^(\s*)(?:([-*+•])|(\d{1,3})[.)、])\s+(.*)$/
const QUOTE = /^\s{0,3}>\s?(.*)$/
const TABLE_RULE = /^\s*\|?\s*:?-{2,}:?\s*(?:\|\s*:?-{2,}:?\s*)*\|?\s*$/

const INLINE = [
  { type: 'code', pattern: /(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/, pick: (m) => m[2].trim() || m[2], leaf: true },
  { type: 'strong', pattern: /\*\*(?=\S)([\s\S]+?\S|\S)\*\*|(?<![\w_])__(?=\S)([\s\S]+?\S|\S)__(?![\w_])/, pick: (m) => m[1] ?? m[2] },
  { type: 'del', pattern: /~~(?=\S)([\s\S]+?)~~/, pick: (m) => m[1] },
  // 下划线斜体要求两侧不是单词字符：snake_case 不能被拆开
  { type: 'em', pattern: /(?<![*\w])\*(?=[^\s*])([^*\n]*[^\s*])\*(?![*\w])|(?<![\w_])_(?=[^\s_])([^_\n]*[^\s_])_(?![\w_])/, pick: (m) => m[1] ?? m[2] },
  // 链接只留文字：悬浮窗里不跳转
  { type: 'link', pattern: /\[([^\]\n]+)\]\((?:[^()\s]|\([^()\s]*\))+(?:\s+"[^"]*")?\)/, pick: (m) => m[1] }
]

/**
 * 行内语法 → [{ type, text } | { type, children }]。`kinds` 限定认哪几种，默认全部。
 */
export function parseInline(source, kinds = null) {
  const rules = kinds ? INLINE.filter((rule) => kinds.includes(rule.type)) : INLINE
  const nodes = []
  let rest = String(source || '')
  while (rest) {
    let best = null
    for (const rule of rules) {
      const match = rule.pattern.exec(rest)
      if (match && (!best || match.index < best.match.index)) best = { rule, match }
    }
    if (!best) {
      nodes.push({ type: 'text', text: rest })
      break
    }
    const { rule, match } = best
    if (match.index > 0) nodes.push({ type: 'text', text: rest.slice(0, match.index) })
    const inner = rule.pick(match)
    nodes.push(rule.leaf ? { type: rule.type, text: inner } : { type: rule.type, children: parseInline(inner, kinds) })
    rest = rest.slice(match.index + match[0].length)
  }
  return nodes
}

function splitRow(line) {
  return line.trim().replace(/^\|/, '').replace(/\|$/, '').split('|').map((cell) => cell.trim())
}

/** Markdown → 块级节点数组。 */
export function parseMarkdown(source) {
  return parseBlocks(String(source || '').replace(/\r\n/g, '\n').split('\n'))
}

function parseBlocks(lines) {
  const blocks = []
  let index = 0
  while (index < lines.length) {
    const line = lines[index]
    if (!line.trim()) {
      index += 1
      continue
    }

    const fence = FENCE.exec(line)
    if (fence) {
      const code = []
      index += 1
      while (index < lines.length && lines[index].trim() !== fence[1]) code.push(lines[index++])
      index += 1
      blocks.push({ type: 'code', lang: fence[2], text: code.join('\n') })
      continue
    }

    const heading = HEADING.exec(line)
    if (heading) {
      blocks.push({ type: 'heading', level: heading[1].length, children: parseInline(heading[2]) })
      index += 1
      continue
    }

    if (RULE.test(line)) {
      blocks.push({ type: 'rule' })
      index += 1
      continue
    }

    if (QUOTE.test(line)) {
      const quoted = []
      while (index < lines.length && QUOTE.test(lines[index])) quoted.push(QUOTE.exec(lines[index++])[1])
      blocks.push({ type: 'quote', children: parseBlocks(quoted) })
      continue
    }

    if (line.includes('|') && TABLE_RULE.test(lines[index + 1] || '')) {
      const head = splitRow(line).map((cell) => parseInline(cell))
      const rows = []
      index += 2
      while (index < lines.length && lines[index].includes('|') && lines[index].trim()) {
        rows.push(splitRow(lines[index++]).map((cell) => parseInline(cell)))
      }
      blocks.push({ type: 'table', head, rows })
      continue
    }

    if (ITEM.test(line)) {
      const { block, next } = parseList(lines, index)
      blocks.push(block)
      index = next
      continue
    }

    const paragraph = []
    while (index < lines.length && lines[index].trim() && (paragraph.length === 0 || !startsBlock(lines[index]))) {
      paragraph.push(lines[index++].trim())
    }
    blocks.push({ type: 'paragraph', children: parseInline(paragraph.join('\n')) })
  }
  return blocks
}

function startsBlock(line) {
  return FENCE.test(line) || HEADING.test(line) || RULE.test(line) || QUOTE.test(line) || ITEM.test(line)
}

/** 同一缩进的连续列表项；更深缩进的内容归到上一项里递归解析。 */
function parseList(lines, start) {
  const [, indentText, bullet, number] = ITEM.exec(lines[start])
  const indent = indentText.length
  const ordered = !bullet
  const items = []
  let index = start
  while (index < lines.length) {
    const line = lines[index]
    const item = ITEM.exec(line)
    if (item && item[1].length <= indent + 1) {
      if (item[1].length < indent || Boolean(item[2]) === ordered) break
      items.push([item[4]])
      index += 1
      continue
    }
    const nested = /^\s/.test(line) && line.trim()
    const gap = !line.trim() && index + 1 < lines.length &&
      (/^\s+\S/.test(lines[index + 1]) || ITEM.exec(lines[index + 1])?.[1].length === indent)
    if (!nested && !gap) break
    items[items.length - 1].push(line.replace(/^\s{1,4}/, ''))
    index += 1
  }
  const block = {
    type: 'list',
    ordered,
    start: ordered ? Number(number) : 1,
    items: items.map((body) => parseBlocks(body))
  }
  return { block, next: index }
}
