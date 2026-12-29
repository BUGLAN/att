// 解读 / 回答的 Markdown 解析（src/components/translate/markdown.mjs）与发送对象说明的单元测试。
import test from 'node:test'
import assert from 'node:assert/strict'

import { parseInline, parseMarkdown } from '../src/components/translate/markdown.mjs'
import { effectiveModel, modelDestination } from '../src/components/translate/modelDestination.mjs'

const plain = (nodes) => nodes.map((node) => node.text ?? plain(node.children)).join('')

test('块级：标题、段落、列表、代码块、引用', () => {
  const blocks = parseMarkdown('### 定义\n反向传播是算法。\n第二行\n\n- 第一\n- 第二\n\n```python\na = 1\n\nb = 2\n```\n> 引用')
  assert.deepEqual(blocks.map((block) => block.type), ['heading', 'paragraph', 'list', 'code', 'quote'])
  assert.equal(plain(blocks[1].children), '反向传播是算法。\n第二行')
  assert.equal(blocks[2].items.length, 2)
  assert.deepEqual([blocks[3].lang, blocks[3].text], ['python', 'a = 1\n\nb = 2'])
})

test('列表：有序起始号、嵌套、项内多段', () => {
  const [list] = parseMarkdown('2. 甲\n   - 子项一\n   - 子项二\n3. 乙\n\n   乙的补充')
  assert.deepEqual([list.ordered, list.start, list.items.length], [true, 2, 2])
  assert.deepEqual(list.items[0].map((block) => block.type), ['paragraph', 'list'])
  assert.equal(list.items[0][1].items.length, 2)
  assert.deepEqual(list.items[1].map((block) => block.type), ['paragraph', 'paragraph'])
})

test('行内：代码、加粗、斜体、链接只留文字，snake_case 不拆', () => {
  assert.deepEqual(parseInline('用 `max_tokens` 控制'), [
    { type: 'text', text: '用 ' },
    { type: 'code', text: 'max_tokens' },
    { type: 'text', text: ' 控制' }
  ])
  assert.deepEqual(parseInline('**加粗**')[0], { type: 'strong', children: [{ type: 'text', text: '加粗' }] })
  assert.equal(parseInline('snake_case_name 和 2 * 3 * 4').length, 1)
  assert.equal(plain(parseInline('见 [文档](https://example.com/a_(b))。')), '见 文档。')
  assert.deepEqual(parseInline('[文档](https://e.com)', ['code', 'strong']), [{ type: 'text', text: '[文档](https://e.com)' }], '译文里的链接原样保留')
})

test('标签当文字：模型输出的 HTML 不会变成节点', () => {
  assert.deepEqual(parseInline('<img src=x onerror=alert(1)>'), [{ type: 'text', text: '<img src=x onerror=alert(1)>' }])
})

test('流式半截语法按文字显示，不报错', () => {
  assert.equal(plain(parseInline('这是 **没写完')), '这是 **没写完')
  assert.deepEqual(parseMarkdown('```js\nlet a')[0], { type: 'code', lang: 'js', text: 'let a' })
  assert.deepEqual(parseMarkdown(''), [])
})

test('表格', () => {
  const [table] = parseMarkdown('| 词 | 义 |\n| --- | --- |\n| a | 甲 |')
  assert.equal(table.type, 'table')
  assert.equal(plain(table.head[1]), '义')
  assert.equal(plain(table.rows[0][0]), 'a')
})

test('发送对象：本地端点不离开本机，在线端点给出名称和域名', () => {
  const providers = [{ id: 'deepseek', name: 'DeepSeek', default_base_url: 'https://api.deepseek.com/v1' }]
  assert.deepEqual(modelDestination({ provider: 'deepseek', name: '我的档案', api_base: null }, providers), {
    local: false, name: '我的档案', host: 'api.deepseek.com'
  })
  assert.equal(modelDestination({ provider: 'custom', name: 'x', api_base: 'http://127.0.0.1:11434/v1' }).local, true)
  assert.equal(modelDestination({ provider: 'ollama', name: '本机' }).local, true)
  assert.equal(modelDestination({ provider: 'custom', name: '内网', api_base: 'http://192.168.1.5:8000' }).local, false)
  assert.equal(modelDestination(null), null)
})

test('实际使用的模型：指定的已删除时不悄悄换成默认模型', () => {
  const models = [{ id: 'a' }, { id: 'b' }]
  assert.equal(effectiveModel(models, '', 'b').id, 'b')
  assert.equal(effectiveModel(models, 'a', 'b').id, 'a')
  assert.equal(effectiveModel(models, 'gone', 'b'), null)
  assert.equal(effectiveModel([], '', ''), null)
})
