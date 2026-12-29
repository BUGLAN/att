// 设计令牌必须先于任何组件/窗口样式引入（与 main.js / floating.js 顺序一致）
import './styles/tokens.css'
import { createApp } from 'vue'
import TranslatePanel from './components/translate/TranslatePanel.vue'
import './styles/page-atoms.css'
import './styles/translate-panel.css'

createApp(TranslatePanel).mount('#app')
