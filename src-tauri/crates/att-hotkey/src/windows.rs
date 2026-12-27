//! Windows 底层键盘监听：WH_KEYBOARD_LL（无需特权）。
//!
//! 命中快捷键的主键事件在钩子里吞掉（返回非零），不再送给前台应用。

use crate::listener::{Shared, Source, RESYNC_INTERVAL_MS};
use crate::SYNTHETIC_EVENT_TAG;
use att_core::settings::hotkey::{hid_from_char, ModSet};
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, KillTimer, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    WM_TIMER,
};

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_ESCAPE: u32 = 0x1B;
/// 未分配的虚拟键码：吞掉 Alt / Win 组合的主键后补发一次，免得单独的 Alt / Win 松开时激活菜单栏或开始菜单
const VK_MASK_KEY: u16 = 0xE8;

fn is_modifier(vk: u32) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

fn is_down(vk: u32) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// Windows 虚拟键码 → HID：设置项只录入字母数字；Esc 由内部取消绑定单独使用。
pub(super) fn hid_from_key(vk: u32) -> Option<u16> {
    if vk == VK_ESCAPE {
        Some(crate::HID_ESCAPE)
    } else {
        char::from_u32(vk).filter(|c| c.is_ascii_alphanumeric()).and_then(hid_from_char)
    }
}

/// 系统真实修饰键状态（防粘滞轮询用）。
pub fn physical_modifiers() -> Option<ModSet> {
    crate::with_synthetic_window(|synthetic, _| (!synthetic).then(|| modifiers_with(None)))
}

/// 修饰键状态：以系统真实键态为准，`current` 为钩子正在处理的那个键（及其新状态）。
///
/// 不能自己记账（旧实现用静态数组随事件翻转）：Win+L 锁屏、UAC 等安全桌面会吞掉
/// 松开事件，记账值从此卡在「按下」——默认 Win+Alt 绑定下单按 Alt 就会误触发录音。
/// 低级钩子回调时系统键态尚未包含当前这次按键，因此当前键用事件自身的状态覆盖。
fn modifiers_with(current: Option<(u32, bool)>) -> ModSet {
    let current = current.map(|(vk, down)| (canonical_modifier(vk), down));
    let down = |vk: u32| match current {
        Some((current_vk, current_down)) if current_vk == vk => current_down,
        _ => is_down(vk),
    };
    ModSet::new(
        down(VK_LCONTROL) || down(VK_RCONTROL),
        down(VK_LMENU) || down(VK_RMENU),
        down(VK_LSHIFT) || down(VK_RSHIFT),
        down(VK_LWIN) || down(VK_RWIN),
    )
}

/// 通用修饰键码归到左侧键（低级钩子通常已给出左右区分的键码）。
fn canonical_modifier(vk: u32) -> u32 {
    match vk {
        VK_CONTROL => VK_LCONTROL,
        VK_MENU => VK_LMENU,
        VK_SHIFT => VK_LSHIFT,
        other => other,
    }
}

/// KBDLLHOOKSTRUCT 只定义了 1..=254。越界事件可能没有对应的松开，不能进入匹配器。
/// 掩护键和落墨模拟的输入（如粘贴的 Ctrl+V）也原样传递。
pub(super) fn key_event(vk: u32, extra: usize, message: u32) -> Option<(u32, bool)> {
    if !(1..=254).contains(&vk) || vk == u32::from(VK_MASK_KEY) || extra == SYNTHETIC_EVENT_TAG as usize {
        return None;
    }
    match message {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some((vk, true)),
        WM_KEYUP | WM_SYSKEYUP => Some((vk, false)),
        _ => None,
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(shared) = SHARED.get() {
            let info = &*(lparam as *const KBDLLHOOKSTRUCT);
            if let Some((vk, down)) = key_event(info.vkCode, info.dwExtraInfo, wparam as u32) {
                if is_modifier(vk) {
                    let modifiers = crate::with_synthetic_window(|synthetic, releases| {
                        if synthetic {
                            if !down {
                                releases.insert(canonical_modifier(vk));
                            }
                            None
                        } else {
                            Some(modifiers_with(Some((vk, down))))
                        }
                    });
                    if let Some(modifiers) = modifiers {
                        shared.on_modifiers(modifiers, Source::Modifiers);
                    }
                } else {
                    // 非修饰键事件也顺带校正一次修饰键（与 macOS 每个事件带完整 flags 对齐）
                    let sampled_modifiers = physical_modifiers();
                    if let Some(modifiers) = sampled_modifiers {
                        shared.on_modifiers(modifiers, Source::Key);
                    }
                    let hid = hid_from_key(vk);
                    if shared.on_key(vk, hid, down) {
                        if down {
                            if let Some(mods) = sampled_modifiers {
                                if mods.alt || mods.meta {
                                    send_mask_key();
                                }
                            }
                        }
                        return 1;
                    }
                }
            }
        }
    }
    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

fn send_mask_key() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_MASK_KEY,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: SYNTHETIC_EVENT_TAG as usize,
            },
        },
    };
    let inputs = [key(0), key(KEYEVENTF_KEYUP)];
    unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
}

/// 在专用线程上安装低级键盘钩子并泵消息。
pub fn spawn(shared: Arc<Shared>) -> Result<(), String> {
    if SHARED.set(shared.clone()).is_err() {
        return Err("键盘监听已启动".into());
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new()
        .name("att-hotkey-windows".into())
        .spawn(move || unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), module, 0);
            if hook.is_null() {
                let _ = ready_tx.send(Err("安装键盘钩子失败".into()));
                return;
            }
            // 钩子返回后系统才更新异步键态。在同一消息循环校正，避免另一线程把刚按下的键当成已松开。
            let timer = SetTimer(std::ptr::null_mut(), 0, RESYNC_INTERVAL_MS, None);
            if timer == 0 {
                let error = std::io::Error::last_os_error();
                UnhookWindowsHookEx(hook);
                let _ = ready_tx.send(Err(format!("启动热键校正定时器失败: {error}")));
                return;
            }
            crate::listener::set_suppresses_keys(true);
            let _ = ready_tx.send(Ok(()));
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.hwnd.is_null() && msg.message == WM_TIMER && msg.wParam == timer {
                    shared.resync_windows(|| modifiers_with(None), is_down);
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            KillTimer(std::ptr::null_mut(), timer);
            UnhookWindowsHookEx(hook);
        })
        .map_err(|e| format!("无法启动热键线程: {e}"))?;
    ready_rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap_or_else(|_| Err("键盘监听启动超时".into()))
}

// 模拟输入窗口是进程级状态，涉及它的测试不能并行修改或采样。
#[cfg(test)]
pub(super) static SYNTHETIC_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::{hid_from_key, physical_modifiers};

    #[test]
    fn esc_映射到_hid_供内部取消绑定使用() {
        assert_eq!(hid_from_key(super::VK_ESCAPE), Some(crate::HID_ESCAPE));
        assert_eq!(hid_from_key(b'R' as u32), att_core::settings::hotkey::hid_from_char('r'));
    }

    #[test]
    fn 合成窗口跳过键态校正并记住物理松开() {
        let _guard = super::SYNTHETIC_TEST_LOCK.lock().unwrap();
        let vk = super::VK_LMENU;
        crate::begin_synthetic();
        assert_eq!(physical_modifiers(), None);
        crate::with_synthetic_window(|_, releases| {
            releases.insert(vk);
        });
        assert!(crate::synthetic_modifier_released(vk as u16));
        crate::end_synthetic();
        assert!(!crate::synthetic_modifier_released(vk as u16));
    }
}
