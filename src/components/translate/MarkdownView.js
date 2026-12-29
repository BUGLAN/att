import { computed, h } from 'vue'
import { parseInline, parseMarkdown } from './markdown.mjs'

const INLINE_TAGS = { strong: 'strong', em: 'em', del: 'del', link: 'span' }

function renderInline(nodes) {
  return nodes.map((node) => {
    if (node.type === 'text') {
      // 段落里的单个换行也换行：模型常用它分行
      return node.text.split('\n').flatMap((line, index) => (index ? [h('br'), line] : [line]))
    }
    if (node.type === 'code') return h('code', node.text)
    return h(INLINE_TAGS[node.type], node.type === 'link' ? { class: 'md-link' } : null, renderInline(node.children))
  })
}

function renderBlock(block) {
  switch (block.type) {
    case 'heading':
      return h('h4', { class: 'md-heading' }, renderInline(block.children))
    case 'code':
      return h('pre', { class: 'md-code' }, h('code', block.text))
    case 'rule':
      return h('hr')
    case 'quote':
      return h('blockquote', block.children.map(renderBlock))
    case 'table':
      return h('div', { class: 'md-table' }, h('table', [
        h('thead', h('tr', block.head.map((cell) => h('th', renderInline(cell))))),
        h('tbody', block.rows.map((row) => h('tr', row.map((cell) => h('td', renderInline(cell))))))
      ]))
    case 'list':
      return h(
        block.ordered ? 'ol' : 'ul',
        block.ordered && block.start !== 1 ? { start: block.start } : null,
        // 只有一段文字的列表项不再包一层段落，行距才紧凑
        block.items.map((item) => h('li', item.map((child, index) => (
          index === 0 && child.type === 'paragraph' ? renderInline(child.children) : renderBlock(child)
        ))))
      )
    default:
      return h('p', renderInline(block.children))
  }
}

/** 译文：保持原样的段落、换行和链接，只把行内代码和加粗显示出来（容器用 white-space: pre-wrap）。 */
export function PlainText(props) {
  return parseInline(props.source, ['code', 'strong']).map((node) => (
    node.type === 'text' ? node.text : h(node.type, node.type === 'code' ? node.text : renderInline(node.children))
  ))
}
PlainText.props = { source: { type: String, default: '' } }

/** 渲染模型输出的 Markdown；只生成节点，不使用 innerHTML。 */
export default {
  name: 'MarkdownView',
  props: { source: { type: String, default: '' } },
  setup(props) {
    const blocks = computed(() => parseMarkdown(props.source))
    return () => h('div', { class: 'md' }, blocks.value.map(renderBlock))
  }
}
