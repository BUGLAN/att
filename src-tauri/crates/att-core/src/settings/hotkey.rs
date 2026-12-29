//! 热键绑定模型：数据结构、归一化与旧版 hotkey 的迁移（平台监听见 att-hotkey）。
//!
//! 设计要点：
//! - 主键用 **USB HID Usage ID**（硬件键位，布局无关）；配置跨平台可移植
//! - 多绑定模型：一个绑定 = 动作 + 触发模式 + 修饰键集合 + 可选主键
//! - 提供与旧版 `{modifiers:["win","alt"], key:"r"|null, display}`
//!   的双向转换（迁移与前端兼容视图用）

use crate::Platform;
use serde::{Deserialize, Serialize};

/// 快捷键动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyAction {
    /// 按住录音：按下开始、松开结束
    Record,
    /// 点按录音：按一下开始、再按一下结束（长段口述不用一直按着）。
    /// 与按住录音各有一条绑定，可以用不同的键；同一个键只能启用其中一种（撞键校验会拒绝）
    RecordToggle,
    /// 显示/唤起主窗口：主窗口在前台时隐藏它（点按切换）
    ShowMainWindow,
    /// 唤起 / 收起剪贴板悬浮框（点按切换）
    ClipboardPanel,
    /// 优化选中文本：取前台应用的选中文字，按「选中文本优化」预设改写后流式输回原处（点按触发）
    RewriteSelection,
    /// 录音会话期间的内部取消键（Esc）。不是设置项，也不会写进 `settings.json`；
    /// 只由键盘监听在录音 Actor 非 Idle 时临时追加。
    CancelRecording,
    /// 语音改写选中文本：按住说出改写要求，识别后与选中文字一起送 LLM（按住触发，默认空）
    VoiceRewriteSelection,
    /// 切换优化预设：按预设列表顺序把录音后自动优化用的默认预设换成下一个（点按触发，默认空）
    CyclePreset,
    /// 翻译选中文本：读取前台应用的选区，在旁边的悬浮窗里翻译（点按触发，再按一次收起）
    TranslateSelection,
    /// 点按唤起助手、按住说出指令，默认都留空。
    AssistantOpen,
    AssistantVoice,
    /// 运行时按组合键区分匹配器。技能 ID 单独持久化，不依赖目录顺序。
    #[serde(skip)]
    AssistantSkill(ModSet, Option<u16>),
    /// 翻译悬浮窗显示期间的内部收起键（Esc）。与 [`HotkeyAction::CancelRecording`] 一样不是设置项。
    DismissTranslation,
}

impl HotkeyAction {
    /// 录音按住键、语音改写和助手语音指令松开时结束，其余动作点按触发。
    pub fn trigger(self) -> TriggerMode {
        match self {
            HotkeyAction::Record | HotkeyAction::VoiceRewriteSelection | HotkeyAction::AssistantVoice => {
                TriggerMode::Hold
            }
            _ => TriggerMode::Toggle,
        }
    }

    /// 是否是录音动作（按住 / 点按）。
    pub fn is_record(self) -> bool {
        matches!(self, HotkeyAction::Record | HotkeyAction::RecordToggle)
    }

    /// 只在运行时临时追加的内部动作：不写进 `settings.json`，也不参与录入校验。
    pub fn is_internal(self) -> bool {
        matches!(self, HotkeyAction::CancelRecording | HotkeyAction::DismissTranslation)
    }

    /// 中文名（撞键提示等文案用）。
    pub fn label(self) -> &'static str {
        match self {
            HotkeyAction::Record => "按住录音",
            HotkeyAction::RecordToggle => "点按录音",
            HotkeyAction::ShowMainWindow => "显示主窗口",
            HotkeyAction::ClipboardPanel => "剪贴板悬浮框",
            HotkeyAction::RewriteSelection => "优化选中文本",
            HotkeyAction::CancelRecording => "取消录音",
            HotkeyAction::VoiceRewriteSelection => "语音改写选中文本",
            HotkeyAction::CyclePreset => "切换优化预设",
            HotkeyAction::TranslateSelection => "翻译选中文本",
            HotkeyAction::AssistantOpen => "唤起助手",
            HotkeyAction::AssistantVoice => "助手语音指令",
            HotkeyAction::AssistantSkill(..) => "助手技能",
            HotkeyAction::DismissTranslation => "收起翻译悬浮窗",
        }
    }
}

/// 触发模式：由动作决定（见 [`HotkeyAction::trigger`]），存盘字段只为兼容旧数据。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    /// 点按：按下切换开始/停止
    Toggle,
    /// 按住：按下开始、松开结束（旧版唯一模式，迁移默认值）
    Hold,
}

/// 修饰键集合（旧版的 win/cmd 统一归一到 meta；mac 上显示为 ⌘）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ModSet {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ctrl: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shift: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub meta: bool,
}

impl ModSet {
    pub fn new(ctrl: bool, alt: bool, shift: bool, meta: bool) -> Self {
        Self { ctrl, alt, shift, meta }
    }

    pub fn is_empty(&self) -> bool {
        !self.ctrl && !self.alt && !self.shift && !self.meta
    }

    pub fn len(&self) -> usize {
        self.ctrl as usize + self.alt as usize + self.shift as usize + self.meta as usize
    }

    /// 是否包含另一集合的全部修饰键。
    pub fn contains(&self, other: &ModSet) -> bool {
        (self.ctrl || !other.ctrl)
            && (self.alt || !other.alt)
            && (self.shift || !other.shift)
            && (self.meta || !other.meta)
    }

    /// 从旧版修饰键名解析（win/cmd → meta；未知项忽略；去重）。
    pub fn from_legacy_names(names: &[serde_json::Value]) -> Self {
        let mut set = ModSet::default();
        for name in names {
            match name.as_str().map(str::trim).map(str::to_lowercase).as_deref() {
                Some("ctrl") => set.ctrl = true,
                Some("alt") => set.alt = true,
                Some("shift") => set.shift = true,
                Some("win") | Some("cmd") | Some("meta") | Some("super") => set.meta = true,
                _ => {}
            }
        }
        set
    }
}

/// 技能只需存储组合键，动作由运行时构造，清空时直接移除条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillHotkey {
    pub modifiers: ModSet,
    pub hid_key: Option<u16>,
}

impl SkillHotkey {
    pub fn binding(self) -> HotkeyBinding {
        HotkeyBinding {
            action: HotkeyAction::AssistantSkill(self.modifiers, self.hid_key),
            trigger: TriggerMode::Toggle,
            modifiers: self.modifiers,
            hid_key: self.hid_key,
            enabled: true,
        }
    }
}

/// 一条快捷键绑定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub action: HotkeyAction,
    pub trigger: TriggerMode,
    pub modifiers: ModSet,
    /// USB HID Usage ID（键盘/键区页 0x07）。None = 纯修饰键组合。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hid_key: Option<u16>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

/// 键盘监听使用的只读绑定快照，不包含触发模式等监听不需要的设置字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeySpec {
    pub action: HotkeyAction,
    pub modifiers: ModSet,
    pub hid_key: Option<u16>,
}

impl HotkeySpec {
    pub fn from_binding(binding: &HotkeyBinding) -> Self {
        Self { action: binding.action, modifiers: binding.modifiers, hid_key: binding.hid_key }
    }
}

fn default_enabled() -> bool {
    true
}

impl HotkeyBinding {
    /// Windows `Win+Alt`、macOS `⌘⇧R`、Linux `Ctrl+Shift+R`，触发模式默认按住。
    pub fn default_binding(platform: Platform) -> Self {
        let (modifiers, hid_key) = match platform {
            Platform::Windows => (ModSet::new(false, true, false, true), None),
            Platform::Macos => (ModSet::new(false, false, true, true), hid_from_char('r')),
            Platform::Linux => (ModSet::new(true, false, true, false), hid_from_char('r')),
        };
        Self { action: HotkeyAction::Record, trigger: TriggerMode::Hold, modifiers, hid_key, enabled: true }
    }

    /// 各动作的平台默认绑定。剪贴板悬浮框默认 `⌃⌥V` / `Ctrl+Alt+V`：
    /// 监听是只听不吞的，组合键同时会送到前台应用，所以避开会打出字符的 `⌥V` 和常见的 `⌘⇧V`。
    /// 优化选中文本默认 `⌥A` / `Alt+A`：有「辅助功能」权限时主键会被吞掉（不会打出 `å`），
    /// 而这个功能本身就要靠辅助功能权限去复制选区、输回文字。
    pub fn default_for(action: HotkeyAction, platform: Platform) -> Self {
        match action {
            HotkeyAction::ClipboardPanel => Self {
                action,
                trigger: TriggerMode::Toggle,
                modifiers: ModSet::new(true, true, false, false),
                hid_key: hid_from_char('v'),
                enabled: true,
            },
            HotkeyAction::RewriteSelection => Self {
                action,
                trigger: TriggerMode::Toggle,
                modifiers: ModSet::new(false, true, false, false),
                hid_key: hid_from_char('a'),
                enabled: true,
            },
            // 翻译选中文本默认 `⌥T` / `Alt+T`：和优化选中文本一样只带 Alt，主键由可拦截的监听吞掉
            HotkeyAction::TranslateSelection => Self {
                action,
                trigger: TriggerMode::Toggle,
                modifiers: ModSet::new(false, true, false, false),
                hid_key: hid_from_char('t'),
                enabled: true,
            },
            // 显示主窗口默认不启用（快捷键为空）：用户需要时再录入
            HotkeyAction::ShowMainWindow => {
                Self { action, trigger: TriggerMode::Toggle, enabled: false, ..Self::default_binding(platform) }
            }
            // 语音改写需要用户先选定一个顺手的键：默认留空，录入后才启用
            HotkeyAction::VoiceRewriteSelection | HotkeyAction::AssistantVoice => {
                Self { action, trigger: TriggerMode::Hold, modifiers: ModSet::default(), hid_key: None, enabled: false }
            }
            // 切换优化预设同样默认留空：录入后才启用
            HotkeyAction::CyclePreset | HotkeyAction::AssistantOpen => Self {
                action,
                trigger: TriggerMode::Toggle,
                modifiers: ModSet::default(),
                hid_key: None,
                enabled: false,
            },
            // 点按录音默认不启用（快捷键为空）：组合与按住录音的默认值相同，用户录入新键后才启用
            HotkeyAction::RecordToggle => {
                Self { action, trigger: TriggerMode::Toggle, enabled: false, ..Self::default_binding(platform) }
            }
            _ => Self { action, ..Self::default_binding(platform) },
        }
    }

    /// 两条绑定是否是同一组按键（不看动作、触发模式与开关）。
    pub fn same_combo(&self, other: &HotkeyBinding) -> bool {
        self.modifiers == other.modifiers && self.hid_key == other.hid_key
    }

    /// 设置页可录入的启用绑定是否合规。未启用的绑定和内部取消键不参与校验。
    pub fn is_valid(&self) -> bool {
        if !self.enabled || self.action.is_internal() {
            return true;
        }
        if self.modifiers.is_empty() {
            return false;
        }
        match self.hid_key {
            Some(hid_key) => char_from_hid(hid_key).is_some(),
            None => self.modifiers.len() >= 2,
        }
    }

    /// 兼容旧版的主键字符（仅字母数字在旧格式里存在）。
    pub fn legacy_key_char(&self) -> Option<String> {
        self.hid_key.and_then(char_from_hid).map(|c| c.to_string())
    }

    /// 旧版视图 `{modifiers, key, display}`（前端 stores/settings.js 仍消费此形状）。
    pub fn to_legacy(&self, platform: Platform) -> serde_json::Value {
        serde_json::json!({
            "modifiers": self.legacy_modifier_names(platform),
            "key": self.legacy_key_char(),
            "display": self.display(platform),
        })
    }

    /// 旧版修饰键名（win32/linux 上 meta→"win"；darwin 上 meta→"cmd"）。
    pub fn legacy_modifier_names(&self, platform: Platform) -> Vec<&'static str> {
        let mut names = Vec::new();
        let meta_name = match platform {
            Platform::Macos => "cmd",
            _ => "win",
        };
        // 与旧版排序优先级一致：cmd/win < ctrl < alt < shift
        if self.modifiers.meta {
            names.push(meta_name);
        }
        if self.modifiers.ctrl {
            names.push("ctrl");
        }
        if self.modifiers.alt {
            names.push("alt");
        }
        if self.modifiers.shift {
            names.push("shift");
        }
        names
    }

    /// 展示名：macOS 用符号紧凑拼接（⌘⇧R），其余用 `Ctrl+Shift+R`。
    pub fn display(&self, platform: Platform) -> String {
        let key = self.hid_key.and_then(char_from_hid);
        if platform == Platform::Macos {
            let mut out = String::new();
            if self.modifiers.meta {
                out.push('⌘');
            }
            if self.modifiers.ctrl {
                out.push('⌃');
            }
            if self.modifiers.alt {
                out.push('⌥');
            }
            if self.modifiers.shift {
                out.push('⇧');
            }
            if let Some(k) = key {
                out.push(k.to_ascii_uppercase());
            }
            out
        } else {
            let parts: Vec<String> = self
                .legacy_modifier_names(platform)
                .iter()
                .map(|m| match *m {
                    "win" => "Win".to_string(),
                    other => other.replace("ctrl", "Ctrl").replace("alt", "Alt").replace("shift", "Shift"),
                })
                .chain(key.map(|k| k.to_ascii_uppercase().to_string()))
                .collect();
            parts.join("+")
        }
    }
}

// ============ USB HID 键码表（键盘页 0x07，字母数字区） ============
// 只覆盖设置页能录入的字母数字主键（与旧数据迁移一致）；F 区 / 方向键等需要时再补。

const HID_A: u16 = 0x04;
const HID_ONE: u16 = 0x1E;
const HID_ZERO: u16 = 0x27;

/// 单字符（a-z / 0-9）→ HID Usage ID。
pub fn hid_from_char(c: char) -> Option<u16> {
    let c = c.to_ascii_lowercase();
    if c.is_ascii_lowercase() {
        Some(HID_A + (c as u16 - 'a' as u16))
    } else if c.is_ascii_digit() {
        if c == '0' {
            Some(HID_ZERO)
        } else {
            Some(HID_ONE + (c as u16 - '1' as u16))
        }
    } else {
        None
    }
}

/// HID Usage ID → 单字符（仅覆盖字母数字区，其余返回 None，展示由平台层按键名解析）。
pub fn char_from_hid(hid: u16) -> Option<char> {
    match hid {
        HID_A..=0x1D => Some((b'a' + (hid - HID_A) as u8) as char),
        HID_ONE..=0x26 => Some((b'1' + (hid - HID_ONE) as u8) as char),
        HID_ZERO => Some('0'),
        _ => None,
    }
}

/// 旧版 `{modifiers, key, display}` → 新绑定（迁移 & 前端 PUT 兼容入口）。
/// key 仅接受单字母数字（旧版约束）；不合法时回落平台默认。
pub fn binding_from_legacy(platform: Platform, value: &serde_json::Value) -> HotkeyBinding {
    combo_from_legacy(value)
        .map(|(modifiers, hid_key)| HotkeyBinding {
            action: HotkeyAction::Record,
            trigger: TriggerMode::Hold,
            modifiers,
            hid_key,
            enabled: true,
        })
        .unwrap_or_else(|| HotkeyBinding::default_binding(platform))
}

/// 旧版 `{modifiers, key}` → 组合键；不合法（单修饰键且无主键等）返回 None。
pub fn combo_from_legacy(value: &serde_json::Value) -> Option<(ModSet, Option<u16>)> {
    let modifiers =
        value.get("modifiers").and_then(|m| m.as_array()).map(|arr| ModSet::from_legacy_names(arr)).unwrap_or_default();
    let hid_key = value.get("key").and_then(|k| k.as_str()).and_then(|s| s.chars().next()).and_then(hid_from_char);

    // 旧版规则：无主键时至少 2 个修饰键，否则视为非法
    let valid = if hid_key.is_some() { !modifiers.is_empty() } else { modifiers.len() >= 2 };
    valid.then_some((modifiers, hid_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 默认绑定_三平台与旧版一致() {
        let win = HotkeyBinding::default_binding(Platform::Windows);
        assert_eq!(win.display(Platform::Windows), "Win+Alt");
        assert!(win.hid_key.is_none());

        let mac = HotkeyBinding::default_binding(Platform::Macos);
        assert_eq!(mac.display(Platform::Macos), "⌘⇧R");
        assert_eq!(mac.hid_key, Some(0x15)); // 'r' = 0x04 + 17

        let linux = HotkeyBinding::default_binding(Platform::Linux);
        assert_eq!(linux.display(Platform::Linux), "Ctrl+Shift+R");
    }

    #[test]
    fn 旧格式往返转换() {
        let legacy = serde_json::json!({"modifiers": ["win", "alt"], "key": null});
        let binding = binding_from_legacy(Platform::Windows, &legacy);
        assert!(binding.modifiers.meta && binding.modifiers.alt);
        assert!(binding.hid_key.is_none());
        assert_eq!(binding.display(Platform::Windows), "Win+Alt");

        let legacy_r = serde_json::json!({"modifiers": ["shift", "ctrl"], "key": "R"});
        let binding = binding_from_legacy(Platform::Linux, &legacy_r);
        assert_eq!(binding.legacy_key_char().as_deref(), Some("r"));
        assert_eq!(binding.display(Platform::Linux), "Ctrl+Shift+R");
        assert_eq!(binding.display(Platform::Macos), "⌃⇧R");
    }

    #[test]
    fn 旧格式非法时回退平台默认() {
        // 单修饰键且无主键 → 旧版判非法
        let bad = serde_json::json!({"modifiers": ["ctrl"], "key": null});
        let binding = binding_from_legacy(Platform::Windows, &bad);
        assert_eq!(binding, HotkeyBinding::default_binding(Platform::Windows));
    }

    #[test]
    fn 剪贴板悬浮框默认_点按的_ctrl_alt_v() {
        let binding = HotkeyBinding::default_for(HotkeyAction::ClipboardPanel, Platform::Macos);
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        assert_eq!(binding.display(Platform::Macos), "⌃⌥V");
        assert_eq!(binding.display(Platform::Windows), "Ctrl+Alt+V");
        assert!(!binding.same_combo(&HotkeyBinding::default_binding(Platform::Macos)));
    }

    #[test]
    fn 优化选中文本默认_点按的_alt_a() {
        let binding = HotkeyBinding::default_for(HotkeyAction::RewriteSelection, Platform::Macos);
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        assert_eq!(binding.display(Platform::Macos), "⌥A");
        assert_eq!(binding.display(Platform::Windows), "Alt+A");
        for other in [
            HotkeyBinding::default_binding(Platform::Macos),
            HotkeyBinding::default_binding(Platform::Windows),
            HotkeyBinding::default_for(HotkeyAction::ClipboardPanel, Platform::Macos),
        ] {
            assert!(!binding.same_combo(&other));
        }
        assert_eq!(serde_json::to_value(HotkeyAction::RewriteSelection).unwrap(), "rewrite_selection");
    }

    #[test]
    fn 翻译选中文本默认_点按的_alt_t() {
        let binding = HotkeyBinding::default_for(HotkeyAction::TranslateSelection, Platform::Macos);
        assert!(binding.enabled, "快捷键翻译默认开启");
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        assert_eq!(binding.display(Platform::Macos), "⌥T");
        assert_eq!(binding.display(Platform::Windows), "Alt+T");
        assert_eq!(HotkeyAction::TranslateSelection.label(), "翻译选中文本");
        assert_eq!(serde_json::to_value(HotkeyAction::TranslateSelection).unwrap(), "translate_selection");
        assert!(HotkeyAction::DismissTranslation.is_internal() && !HotkeyAction::TranslateSelection.is_internal());
    }

    #[test]
    fn 语音改写选中文本默认_按住且为空() {
        for platform in [Platform::Macos, Platform::Windows, Platform::Linux] {
            let binding = HotkeyBinding::default_for(HotkeyAction::VoiceRewriteSelection, platform);
            assert!(!binding.enabled, "默认快捷键为空");
            assert_eq!(binding.trigger, TriggerMode::Hold);
            assert_eq!(binding.display(platform), "");
            assert!(binding.hid_key.is_none() && binding.modifiers.is_empty());
        }
        assert_eq!(HotkeyAction::VoiceRewriteSelection.trigger(), TriggerMode::Hold);
        assert_eq!(HotkeyAction::VoiceRewriteSelection.label(), "语音改写选中文本");
        assert_eq!(serde_json::to_value(HotkeyAction::VoiceRewriteSelection).unwrap(), "voice_rewrite_selection");
    }

    #[test]
    fn 切换优化预设默认_点按且为空() {
        for platform in [Platform::Macos, Platform::Windows, Platform::Linux] {
            let binding = HotkeyBinding::default_for(HotkeyAction::CyclePreset, platform);
            assert!(!binding.enabled, "默认快捷键为空");
            assert_eq!(binding.trigger, TriggerMode::Toggle);
            assert_eq!(binding.display(platform), "");
        }
        assert_eq!(HotkeyAction::CyclePreset.trigger(), TriggerMode::Toggle);
        assert_eq!(HotkeyAction::CyclePreset.label(), "切换优化预设");
        assert_eq!(serde_json::to_value(HotkeyAction::CyclePreset).unwrap(), "cycle_preset");
    }

    #[test]
    fn 点按录音默认_未启用且触发方式为点按() {
        let binding = HotkeyBinding::default_for(HotkeyAction::RecordToggle, Platform::Windows);
        assert!(!binding.enabled, "默认快捷键为空，不和按住录音抢键");
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        assert_eq!(HotkeyAction::RecordToggle.trigger(), TriggerMode::Toggle);
        assert_eq!(HotkeyAction::Record.trigger(), TriggerMode::Hold);
        assert_eq!(serde_json::to_value(HotkeyAction::RecordToggle).unwrap(), "record_toggle");
    }

    #[test]
    fn 显示主窗口默认_点按且未启用() {
        let binding = HotkeyBinding::default_for(HotkeyAction::ShowMainWindow, Platform::Macos);
        assert!(!binding.enabled, "默认不绑定，避免悄悄占用按键");
        assert_eq!(binding.trigger, TriggerMode::Toggle);
        assert_eq!(HotkeyAction::ShowMainWindow.trigger(), TriggerMode::Toggle);
        assert_eq!(HotkeyAction::ShowMainWindow.label(), "显示主窗口");
        assert_eq!(serde_json::to_value(HotkeyAction::ShowMainWindow).unwrap(), "show_main_window");
    }

    #[test]
    fn hid_字母数字映射() {
        assert_eq!(hid_from_char('a'), Some(0x04));
        assert_eq!(hid_from_char('Z'), Some(0x1D));
        assert_eq!(hid_from_char('1'), Some(0x1E));
        assert_eq!(hid_from_char('0'), Some(0x27));
        assert_eq!(hid_from_char('!'), None, "非字母数字（旧版 Shift+数字的 char）不在映射内");
        assert_eq!(char_from_hid(0x04), Some('a'));
    }

    #[test]
    fn 校验_启用绑定组合规则() {
        let mut binding = HotkeyBinding::default_for(HotkeyAction::Record, Platform::Macos);
        assert!(binding.is_valid(), "默认 ⌘⇧R 合规");

        binding.modifiers = ModSet::default();
        binding.hid_key = None;
        assert!(!binding.is_valid(), "空组合不能启用");

        binding.modifiers = ModSet::new(true, false, false, false);
        assert!(!binding.is_valid(), "只有一个修饰键且无主键不能启用");

        binding.modifiers = ModSet::new(true, false, false, true);
        assert!(binding.is_valid(), "纯修饰键组合至少两个修饰键");

        binding.modifiers = ModSet::new(true, false, false, false);
        binding.hid_key = hid_from_char('r');
        assert!(binding.is_valid(), "一个修饰键加字母主键合规");

        binding.modifiers = ModSet::default();
        assert!(!binding.is_valid(), "主键必须同时有修饰键");

        binding.modifiers = ModSet::new(true, false, false, false);
        binding.hid_key = Some(0x90);
        assert!(!binding.is_valid(), "主键只接受字母或数字");

        binding.enabled = false;
        assert!(binding.is_valid(), "未启用的绑定不校验");

        binding = HotkeyBinding {
            action: HotkeyAction::CancelRecording,
            trigger: TriggerMode::Toggle,
            modifiers: ModSet::default(),
            hid_key: Some(0x29),
            enabled: true,
        };
        assert!(binding.is_valid(), "内部 Esc 不校验");
    }

    #[test]
    fn 校验_mac与windows默认绑定均合规() {
        for platform in [Platform::Macos, Platform::Windows] {
            for action in [
                HotkeyAction::Record,
                HotkeyAction::RecordToggle,
                HotkeyAction::ShowMainWindow,
                HotkeyAction::ClipboardPanel,
                HotkeyAction::RewriteSelection,
                HotkeyAction::VoiceRewriteSelection,
                HotkeyAction::CyclePreset,
                HotkeyAction::TranslateSelection,
            ] {
                let binding = HotkeyBinding::default_for(action, platform);
                assert!(binding.is_valid(), "{} 的 {:?} 默认绑定应合规", platform.as_str(), action);
            }
        }
    }
}
