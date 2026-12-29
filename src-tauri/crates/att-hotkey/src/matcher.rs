//! 平台无关的热键匹配状态机。
//!
//! - 匹配条件：当前修饰键集合 **精确等于** 绑定的修饰键；
//!   有主键时按下的非修饰键恰好只有该主键，纯修饰键组合时不能有其他键按下。
//! - 匹配成立且未锁存 → `Pressed`（锁存）；锁存后条件不再成立 → `Released`。
//! - 纯修饰键组合锁存期间按下其他键：只要修饰键集合不变就保持（不误发 release）。
//! - 纯修饰键组合锁存后只抬起一部分不算松开，全部抬起才 `Released`：实测按住 ⌘⌥ 说话时系统会报告
//!   ⌘ 抬起 200~400ms 又按回（⌥ 一直按着），按「少一个就算松开」会把一句话从中间截断。
//!   按下了组合以外的修饰键仍立即算松开（用户换去按别的快捷键了）。
//! - 按键自动重复时只触发一次。

use crate::{HotkeyAction, HotkeySpec, KeyPhase};
use att_core::settings::hotkey::ModSet;
use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Matcher {
    spec: Option<HotkeySpec>,
    mods: ModSet,
    /// 按下的非修饰键：原始键码 → 可选 HID。校正时两者一起删除。
    keys: BTreeMap<u32, Option<u16>>,
    latched: bool,
}

impl Matcher {
    pub fn is_latched(&self) -> bool {
        self.latched
    }

    /// 当前认定的修饰键集合（触发日志用）。
    pub fn mods(&self) -> ModSet {
        self.mods
    }

    /// 当前认定按着的非修饰键个数（触发日志用：纯修饰键组合因「还按着别的键」不触发时可据此看出）。
    pub fn other_keys(&self) -> usize {
        self.keys.len()
    }

    /// 这个主键事件该不该吞掉：绑定有主键、正是这个键、且组合处于锁存（按下 / 自动重复 / 松开前）。
    /// 纯修饰键组合不吞（修饰键本身不会打出字）。
    pub fn owns_key(&self, hid: Option<u16>) -> bool {
        self.latched && hid.is_some() && self.spec.as_ref().is_some_and(|spec| spec.hid_key == hid)
    }

    /// 切换绑定：变化时清空状态，锁存中则合成一次 release（换键不留粘滞，缺陷 #9）。
    pub fn set_spec(&mut self, spec: Option<HotkeySpec>) -> Option<KeyPhase> {
        if self.spec == spec {
            return None;
        }
        self.spec = spec;
        if std::mem::replace(&mut self.latched, false) {
            return Some(KeyPhase::Released);
        }
        None
    }

    /// 修饰键全集更新（macOS 每个事件都带完整 flags；Windows 由键态推导）。
    pub fn on_modifiers(&mut self, mods: ModSet) -> Option<KeyPhase> {
        self.mods = mods;
        self.refresh()
    }

    pub fn on_key(&mut self, raw: u32, hid: Option<u16>, down: bool) -> Option<KeyPhase> {
        if down {
            self.keys.insert(raw, hid);
        } else {
            self.keys.remove(&raw);
        }
        self.refresh()
    }

    /// Windows 漏收松键时，下一次匹配前剔除残留键。吞掉的主键不一定出现在系统键态里，
    /// 所以锁存中的动作仍由正常松键或修饰键校正解除。清理本身不单独触发动作。
    #[cfg(any(windows, test))]
    pub(crate) fn prune_released_keys(&mut self, is_down: impl Fn(u32) -> bool) -> usize {
        if self.latched {
            return 0;
        }
        let before = self.keys.len();
        self.keys.retain(|&raw, _| is_down(raw));
        before - self.keys.len()
    }

    /// 锁存期间校正修饰键；带主键的组合失配时一并清空普通键。
    pub fn resync(&mut self, physical_mods: ModSet) -> Option<KeyPhase> {
        if !self.latched {
            return None;
        }
        self.mods = physical_mods;
        let Some(spec) = &self.spec else {
            return self.refresh();
        };
        if spec.hid_key.is_some() && physical_mods != spec.modifiers {
            self.keys.clear();
        }
        self.refresh()
    }

    fn matches(&self) -> bool {
        let Some(spec) = &self.spec else {
            return false;
        };
        if spec.modifiers.is_empty() && spec.hid_key.is_none() {
            return false;
        }
        if self.mods != spec.modifiers {
            return false;
        }
        match spec.hid_key {
            None => self.keys.is_empty(),
            // 内部取消键要在按住录音主键（如 ⌘⇧R）时也能按 Esc：只要求 Esc 按着，其他非修饰键不参与判断。
            Some(key) if spec.action == HotkeyAction::CancelRecording => {
                self.keys.values().any(|&hid| hid == Some(key))
            }
            Some(key) => self.keys.len() == 1 && self.keys.values().next() == Some(&Some(key)),
        }
    }

    fn refresh(&mut self) -> Option<KeyPhase> {
        if self.matches() {
            if !self.latched {
                self.latched = true;
                return Some(KeyPhase::Pressed);
            }
            return None;
        }
        let modifier_only_still_held = self
            .spec
            .as_ref()
            .is_some_and(|spec| spec.hid_key.is_none() && !self.mods.is_empty() && spec.modifiers.contains(&self.mods));
        if self.latched && modifier_only_still_held {
            return None;
        }
        if self.latched {
            self.latched = false;
            return Some(KeyPhase::Released);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use att_core::settings::hotkey::{hid_from_char, HotkeyAction};

    fn spec(mods: ModSet, key: Option<char>) -> Option<HotkeySpec> {
        Some(HotkeySpec { action: HotkeyAction::Record, modifiers: mods, hid_key: key.and_then(hid_from_char) })
    }

    const CMD_ALT: ModSet = ModSet { ctrl: false, alt: true, shift: false, meta: true };
    const CMD: ModSet = ModSet { ctrl: false, alt: false, shift: false, meta: true };

    #[test]
    fn 纯修饰键_按下松开() {
        let mut m = Matcher::default();
        m.set_spec(spec(CMD_ALT, None));
        assert_eq!(m.on_modifiers(CMD), None);
        assert_eq!(m.on_modifiers(CMD_ALT), Some(KeyPhase::Pressed));
        // 锁存期间按其他键：修饰键不变就保持
        assert_eq!(m.on_key(49, None, true), None);
        assert_eq!(m.on_key(49, None, false), None);
        assert_eq!(m.on_modifiers(CMD), None, "只抬起一部分不算松开");
        assert_eq!(m.on_modifiers(ModSet::default()), Some(KeyPhase::Released));
        assert_eq!(m.on_modifiers(CMD), None, "松开后单按其中一个键不触发");
    }

    #[test]
    fn 纯修饰键_按住期间一个键闪断_不打断也不重复触发() {
        const ALT: ModSet = ModSet { ctrl: false, alt: true, shift: false, meta: false };
        let mut m = Matcher::default();
        m.set_spec(spec(CMD_ALT, None));
        assert_eq!(m.on_modifiers(CMD_ALT), Some(KeyPhase::Pressed));
        // 2026-12-14 日志：⌘ 抬起 381ms 又按回，⌥ 一直按着；期间的键态校正也读到只剩 ⌥
        assert_eq!(m.on_modifiers(ALT), None);
        assert_eq!(m.resync(ALT), None);
        assert_eq!(m.on_modifiers(CMD_ALT), None, "按回来还是同一次按住");
        assert_eq!(m.on_modifiers(ALT), None);
        assert_eq!(m.on_modifiers(ModSet::default()), Some(KeyPhase::Released));
    }

    #[test]
    fn 纯修饰键_按下组合以外的修饰键_立即算松开() {
        let mut m = Matcher::default();
        m.set_spec(spec(CMD_ALT, None));
        m.on_modifiers(CMD_ALT);
        let with_shift = ModSet { shift: true, ..CMD_ALT };
        assert_eq!(m.on_modifiers(with_shift), Some(KeyPhase::Released));
    }

    #[test]
    fn 空组合_什么都没按也不匹配() {
        let mut m = Matcher::default();
        m.set_spec(spec(ModSet::default(), None));
        assert_eq!(m.on_modifiers(ModSet::default()), None);
        assert!(!m.is_latched());
    }

    #[test]
    fn 纯修饰键_有其他键按着时不触发() {
        let mut m = Matcher::default();
        m.set_spec(spec(CMD_ALT, None));
        m.on_key(49, None, true);
        assert_eq!(m.on_modifiers(CMD_ALT), None);
    }

    #[test]
    fn 修饰键加主键_自动重复不重复触发() {
        let mut m = Matcher::default();
        m.set_spec(spec(CMD, Some('r')));
        let r = hid_from_char('r');
        m.on_modifiers(CMD);
        assert_eq!(m.on_key(15, r, true), Some(KeyPhase::Pressed));
        assert_eq!(m.on_key(15, r, true), None, "自动重复");
        assert_eq!(m.on_key(15, r, false), Some(KeyPhase::Released));
    }

    #[test]
    fn 主键吞键_按下重复松开都归绑定_纯修饰键不吞() {
        const ALT: ModSet = ModSet { ctrl: false, alt: true, shift: false, meta: false };
        let mut m = Matcher::default();
        m.set_spec(spec(ALT, Some('v')));
        let v = hid_from_char('v');
        m.on_modifiers(ALT);
        m.on_key(9, v, true);
        assert!(m.owns_key(v), "按下即锁存，吞掉");
        m.on_key(9, v, true);
        assert!(m.owns_key(v), "自动重复也吞");
        assert!(!m.owns_key(hid_from_char('c')), "别的键不吞");

        let mut pure = Matcher::default();
        pure.set_spec(spec(CMD_ALT, None));
        pure.on_modifiers(CMD_ALT);
        assert!(pure.is_latched());
        assert!(!pure.owns_key(None));
    }

    #[test]
    fn 未映射的额外普通键阻止_alt_v_误触发() {
        const ALT: ModSet = ModSet { ctrl: false, alt: true, shift: false, meta: false };
        const VK_V: u32 = 0x56;
        const VK_F7: u32 = 0x76;
        let v = hid_from_char('v');

        // Windows F7 没有可用的 HID 主键；它仍进入普通键集合，不能被当成额外的 Alt+V 主键。
        let mut m = Matcher::default();
        m.set_spec(spec(ALT, Some('v')));
        m.on_modifiers(ALT);
        assert_eq!(m.on_key(VK_F7, None, true), None);
        assert_eq!(m.other_keys(), 1);
        assert!(!m.is_latched());
        assert_eq!(m.on_key(VK_F7, None, false), None);
        assert_eq!(m.on_key(VK_V, v, true), Some(KeyPhase::Pressed));
        assert_eq!(m.on_key(VK_V, v, false), Some(KeyPhase::Released));

        let mut with_f7 = Matcher::default();
        with_f7.set_spec(spec(ALT, Some('v')));
        with_f7.on_modifiers(ALT);
        assert_eq!(with_f7.on_key(VK_F7, None, true), None);
        assert_eq!(with_f7.on_key(VK_V, v, true), None);
        assert_eq!(with_f7.other_keys(), 2);
        assert!(!with_f7.is_latched(), "按着的额外 F7 仍计作普通键");
    }

    #[test]
    fn 校正只移除已松开的键_仍按着第三个键时不触发() {
        let alt = ModSet::new(false, true, false, false);
        let mut m = Matcher::default();
        m.set_spec(spec(alt, Some('v')));
        m.on_key(0x56, hid_from_char('v'), true);
        m.on_key(0x76, None, true);
        assert_eq!(m.prune_released_keys(|vk| vk == 0x76), 1);
        assert_eq!(m.on_modifiers(alt), None, "残留的 V 不能让单按 Alt 触发");
        assert_eq!(m.on_key(0x56, hid_from_char('v'), true), None, "F7 仍然按着");
        assert_eq!(m.on_key(0x56, hid_from_char('v'), false), None);
        assert_eq!(m.prune_released_keys(|_| false), 1);
        assert_eq!(m.on_key(0x56, hid_from_char('v'), true), Some(KeyPhase::Pressed));
    }

    #[test]
    fn 换绑定与重同步_合成释放() {
        let mut m = Matcher::default();
        m.set_spec(spec(CMD_ALT, None));
        m.on_modifiers(CMD_ALT);
        assert!(m.is_latched());
        assert_eq!(m.set_spec(spec(CMD, Some('r'))), Some(KeyPhase::Released));

        m.set_spec(spec(CMD_ALT, None));
        m.on_modifiers(CMD_ALT);
        // 松开事件丢失（焦点切换/安全输入），物理键态已全部松开
        assert_eq!(m.resync(ModSet::default()), Some(KeyPhase::Released));
    }
}
