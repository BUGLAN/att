//! macOS 底层键盘监听：CGEventTap。
//!
//! 优先装「可拦截」的监听（需要「辅助功能」权限）：命中快捷键的主键事件直接吞掉，
//! 不再送给前台应用（否则 ⌥V 唤起剪贴板时还会打出一个「√」）。
//! 没有辅助功能权限时退回只读监听（只需「输入监控」）：快捷键照常触发，只是不吞键。

use crate::listener::{Shared, Source};
use crate::SYNTHETIC_EVENT_TAG;
use att_core::settings::hotkey::{hid_from_char, ModSet};
use core_foundation::base::TCFType;
use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Arc;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGEventTapEnable(tap: *mut std::ffi::c_void, enable: bool);
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
}

/// kCGEventSourceStateHIDSystemState
const HID_SYSTEM_STATE: i32 = 1;

static TAP_PORT: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

fn mods_from_flags(flags: CGEventFlags) -> ModSet {
    ModSet::new(
        flags.contains(CGEventFlags::CGEventFlagControl),
        flags.contains(CGEventFlags::CGEventFlagAlternate),
        flags.contains(CGEventFlags::CGEventFlagShift),
        flags.contains(CGEventFlags::CGEventFlagCommand),
    )
}

/// 系统真实修饰键状态（防粘滞轮询用）。
pub fn physical_modifiers() -> Option<ModSet> {
    let raw = unsafe { CGEventSourceFlagsState(HID_SYSTEM_STATE) };
    Some(mods_from_flags(CGEventFlags::from_bits_truncate(raw)))
}

/// ANSI 虚拟键码 → 字母数字（仅用于映射到 HID 主键；其余键只参与「有无其他键」判断）。
fn char_from_keycode(code: i64) -> Option<char> {
    const TABLE: &[(i64, char)] = &[
        (0x00, 'a'),
        (0x01, 's'),
        (0x02, 'd'),
        (0x03, 'f'),
        (0x04, 'h'),
        (0x05, 'g'),
        (0x06, 'z'),
        (0x07, 'x'),
        (0x08, 'c'),
        (0x09, 'v'),
        (0x0B, 'b'),
        (0x0C, 'q'),
        (0x0D, 'w'),
        (0x0E, 'e'),
        (0x0F, 'r'),
        (0x10, 'y'),
        (0x11, 't'),
        (0x12, '1'),
        (0x13, '2'),
        (0x14, '3'),
        (0x15, '4'),
        (0x16, '6'),
        (0x17, '5'),
        (0x19, '9'),
        (0x1A, '7'),
        (0x1C, '8'),
        (0x1D, '0'),
        (0x1F, 'o'),
        (0x20, 'u'),
        (0x22, 'i'),
        (0x23, 'p'),
        (0x25, 'l'),
        (0x26, 'j'),
        (0x28, 'k'),
        (0x2D, 'n'),
        (0x2E, 'm'),
    ];
    TABLE.iter().find(|(k, _)| *k == code).map(|(_, c)| *c)
}

/// macOS 虚拟键码 → HID：设置项只录入字母数字；Esc 由内部取消绑定单独使用。
fn hid_from_keycode(code: i64) -> Option<u16> {
    if code == 0x35 {
        Some(crate::HID_ESCAPE)
    } else {
        char_from_keycode(code).and_then(hid_from_char)
    }
}

/// 本进程发出的事件：发键处打了 [`SYNTHETIC_EVENT_TAG`]；来源进程号兜底（漏打标记的发键点同样跳过）。
fn is_own_event(event: &CGEvent) -> bool {
    event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == SYNTHETIC_EVENT_TAG
        || event.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID) == std::process::id() as i64
}

fn make_tap(shared: Arc<Shared>, options: CGEventTapOptions) -> Result<CGEventTap<'static>, ()> {
    CGEventTap::new(
        CGEventTapLocation::Session,
        CGEventTapPlacement::HeadInsertEventTap,
        options,
        vec![CGEventType::KeyDown, CGEventType::KeyUp, CGEventType::FlagsChanged],
        move |_proxy, event_type, event| {
            match event_type {
                CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
                    // 系统因超时停用了监听：立即重新启用（否则热键静默失效）；停用期间的按键事件已经丢了
                    tracing::warn!(?event_type, "键盘监听被系统停用，已重新启用（期间的按键事件丢失）");
                    let port = TAP_PORT.load(Ordering::SeqCst);
                    if !port.is_null() {
                        unsafe { CGEventTapEnable(port, true) };
                    }
                }
                // 自己模拟的按键（自动输入 / 粘贴）：带的是清零或改写过的修饰键，不能参与匹配
                CGEventType::FlagsChanged | CGEventType::KeyDown | CGEventType::KeyUp if is_own_event(event) => {
                    // 自动输入每个字都会经过这里：只在 trace 级别记，别在键盘回调里刷文件日志
                    tracing::trace!(?event_type, "跳过本应用模拟的按键事件");
                }
                CGEventType::FlagsChanged => {
                    shared.on_modifiers(mods_from_flags(event.get_flags()), Source::Modifiers);
                }
                CGEventType::KeyDown | CGEventType::KeyUp => {
                    let code = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                    let hid = hid_from_keycode(code);
                    shared.on_modifiers(mods_from_flags(event.get_flags()), Source::Key);
                    let physical = (event.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID) == 0)
                        .then(|| mods_from_flags(event.get_flags()));
                    if shared.on_platform_key(code as u32, hid, matches!(event_type, CGEventType::KeyDown), physical) {
                        // 只读监听下 Drop 无效，事件照常送达
                        return CallbackResult::Drop;
                    }
                }
                _ => {}
            }
            CallbackResult::Keep
        },
    )
}

/// 在专用线程上安装事件监听并运行 CFRunLoop。权限缺失时返回 Err（附引导文案）。
pub fn spawn(shared: Arc<Shared>) -> Result<(), String> {
    if !unsafe { CGPreflightListenEventAccess() } {
        // 触发系统授权弹窗（首次）；授权后需重启应用才能生效
        let granted = unsafe { CGRequestListenEventAccess() };
        if !granted {
            return Err("全局快捷键需要「输入监控」权限：请在 系统设置 → 隐私与安全性 → 输入监控 中允许本应用（开发态为启动它的终端），然后重启应用".into());
        }
    }
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
    std::thread::Builder::new()
        .name("att-hotkey-macos".into())
        .spawn(move || {
            let tap = make_tap(shared.clone(), CGEventTapOptions::Default)
                .inspect(|_| crate::listener::set_suppresses_keys(true))
                .or_else(|()| {
                    tracing::warn!("可拦截的键盘监听创建失败（缺少「辅助功能」权限？），退回只读监听：快捷键的按键会同时送到前台应用");
                    make_tap(shared.clone(), CGEventTapOptions::ListenOnly)
                });
            let tap = match tap {
                Ok(tap) => tap,
                Err(()) => {
                    let _ = ready_tx.send(Err("创建键盘监听失败：请在 系统设置 → 隐私与安全性 → 输入监控 中允许本应用后重启".into()));
                    return;
                }
            };
            TAP_PORT.store(tap.mach_port().as_concrete_TypeRef() as *mut _, Ordering::SeqCst);
            let source = match tap.mach_port().create_runloop_source(0) {
                Ok(source) => source,
                Err(()) => {
                    let _ = ready_tx.send(Err("创建键盘监听运行循环失败".into()));
                    return;
                }
            };
            CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopCommonModes });
            tap.enable();
            let _ = ready_tx.send(Ok(()));
            CFRunLoop::run_current();
        })
        .map_err(|e| format!("无法启动热键线程: {e}"))?;
    ready_rx.recv_timeout(std::time::Duration::from_secs(3)).unwrap_or_else(|_| Err("键盘监听启动超时".into()))
}

#[cfg(test)]
mod tests {
    use super::hid_from_keycode;

    #[test]
    fn esc_映射到_hid_供内部取消绑定使用() {
        assert_eq!(hid_from_keycode(0x35), Some(crate::HID_ESCAPE));
        assert_eq!(hid_from_keycode(0x0F), att_core::settings::hotkey::hid_from_char('r'));
    }
}
