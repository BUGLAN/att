// 设置页二级导航的纯模型：分组、页面元数据与搜索匹配（不依赖 Vue，供 tests/test_settings_nav.mjs 锁定）。
// desc 只参与搜索匹配，不在页面上显示（页头只放标题）。
//
// 设置项按「用户想做什么」分页，而不是按实现模块：一页只放一类事情，
// 引擎专属配置只在选中该引擎时出现（见 SettingsAsrPage.vue）。

export const SETTINGS_GROUPS = Object.freeze(['通用', '语音识别', 'AI', '系统'])

export const SETTINGS_SECTIONS = Object.freeze([
  {
    id: 'recording',
    group: '通用',
    label: '录音',
    desc: '输入设备与录音期间的系统行为。',
    keywords: ['麦克风', '输入设备', '暂停其他音频', '静音', '鼠标', '手势', '摇动', '阈值']
  },
  {
    id: 'hotkey',
    group: '通用',
    label: '快捷键',
    desc: '全局录音、优化、翻译与语音改写选中文本的快捷键，窗口在后台时同样生效。',
    keywords: ['快捷键', '热键', '按住', '组合键', 'hotkey', '选中文本', '改写', '语音指令', '翻译', '助手']
  },
  {
    id: 'clipboard',
    group: '通用',
    label: '剪贴板',
    desc: '剪贴板悬浮框：唤起快捷键、选中条目后的动作、尺寸与位置；剪贴板历史的条数与天数上限。',
    keywords: ['剪贴板', '剪切板', '悬浮框', '剪贴板快捷键', '粘贴', '复制', '尺寸', '高度', '宽度', '位置', '历史', '上限', '条数', '保留天数', '自动清理']
  },
  {
    id: 'output',
    group: '通用',
    label: '输出与优化',
    desc: '转写完成后自动优化、复制与粘贴；优化选中文本用的预设。',
    keywords: ['自动优化', 'ai 优化', '预设', '自动复制', '粘贴', '剪贴板', '选中文本', '提示词']
  },
  {
    id: 'asr',
    group: '语音识别',
    label: '识别引擎',
    desc: '选择识别引擎与录音模式；下方只显示当前引擎需要的配置。',
    keywords: ['引擎', 'asr', '豆包', 'token', 'resource id', '接入点', 'chatgpt', '令牌', 'whisper', 'qwen', '百炼', '阿里云', '业务空间', 'sensevoice', 'sense voice', 'tinyasr', '微信输入法', 'wetype', '识别语言', '语言', '录音模式', '单段', '多段', '流式', '静音分段', '阈值', '本地模型', '加载']
  },
  {
    id: 'llm',
    group: 'AI',
    label: 'LLM 服务',
    desc: '供应商档案与模型，决定「AI 优化」与文件校对用哪个模型。',
    keywords: ['llm', '供应商', '模型', 'deepseek', 'openai', 'api key', '默认模型', '思考强度']
  },
  {
    id: 'assistant',
    group: 'AI',
    label: '落墨助手',
    desc: '助手模型、自动查询记录和剪贴板历史、工具调用次数。',
    keywords: ['assistant', 'agent', '权限', '录音历史', '隐私', '自动查询']
  },
  {
    id: 'presets',
    group: 'AI',
    label: '技能管理',
    desc: '管理助手技能与录音优化预设，编辑提示词并测试效果。',
    keywords: ['提示词', '预设', 'prompt', '默认预设', '自定义', '新增预设', '编辑预设', '常用', '关键词', '专属模型']
  },
  {
    id: 'translate',
    group: 'AI',
    label: '划词助手',
    desc: '设置标准取词或智能取词、识别选中自动复制、单图标或常用技能工具栏、划词翻译与排除的应用。',
    keywords: ['翻译', '划词', '取词', '译文', '解读', '词典', '目标语言', '源语言', '排除应用', '翻译模型', 'translate']
  },
  {
    id: 'startup-window',
    group: '系统',
    label: '启动与窗口',
    desc: '登录系统时自动启动，以及关闭主窗口后的驻留方式。',
    keywords: ['开机自启', '登录时启动', '启动', '登录项', '关闭窗口', '托盘', '后台', '退出']
  },
  {
    id: 'permissions',
    group: '系统',
    label: '权限',
    desc: '录音、快捷键与自动粘贴依赖的系统授权。',
    keywords: ['权限', '授权', '麦克风权限', '输入监控', '辅助功能']
  },
  {
    id: 'diagnostics',
    group: '系统',
    label: '诊断',
    desc: '服务状态、划词检测、数据目录与运行日志；外部 API 令牌与转写目录；各部分占用、录音音频保留天数、清理孤儿音频。',
    keywords: ['诊断', '后端', '连接', '数据目录', '日志', '提示词目录', '存储', '占用', '空间', '磁盘', '录音音频', '保留天数', '孤儿音频', '清理', '外部 api', '令牌', 'token', '转写目录', '授权目录']
  },
  {
    id: 'about',
    group: '系统',
    label: '关于',
    desc: '版本信息、检查更新与自动下载更新。',
    keywords: ['关于', '版本', '更新', '检查更新', '自动下载', '升级', '新版本']
  }
])

export const DEFAULT_SECTION_ID = 'recording'

export function findSection(id) {
  return SETTINGS_SECTIONS.find((section) => section.id === id) || null
}

/** 合法的页面 id（未知值回落默认页，用于恢复上次停留页或外部跳转）。 */
export function resolveSectionId(id) {
  return findSection(id) ? id : DEFAULT_SECTION_ID
}

/** 搜索匹配：标题 / 描述 / 关键词，大小写不敏感、忽略首尾空白；空查询匹配全部。 */
export function sectionMatches(section, query) {
  const needle = String(query || '').trim().toLowerCase()
  if (!needle) {
    return true
  }
  return [section.label, section.desc, ...section.keywords].some((text) => text.toLowerCase().includes(needle))
}

/**
 * 按分组组织导航；带查询时只保留命中的页面并去掉空分组。
 * 返回 [{ label, items: [section] }]，顺序与 SETTINGS_GROUPS / SETTINGS_SECTIONS 一致。
 */
export function buildNavGroups(query = '') {
  return SETTINGS_GROUPS
    .map((label) => ({
      label,
      items: SETTINGS_SECTIONS.filter((section) => section.group === label && sectionMatches(section, query))
    }))
    .filter((group) => group.items.length > 0)
}
