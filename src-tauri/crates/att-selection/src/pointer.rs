//! 鼠标按键监听：识别选择手势、判断「点了别处」。只在需要时才监听，回调在监听线程上，不要阻塞。
//!
//! - macOS：只读的鼠标事件监听，关闭时不存在；
//! - Windows：定时读按键与光标位置。不用 WH_MOUSE_LL：那个钩子串在系统的鼠标输入路径上，
//!   本进程一卡，整个系统的光标跟着卡（与 `att_hotkey::shake` 同样的取舍）。读不到滚轮，
//!   滚动由调用方靠复查选区发现。

use crate::gesture::Gesture;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerEvent {
    /// 按下任意键
    Down(f64, f64),
    /// 松开左键
    Up(Gesture),
    /// 滚动（光标位置）
    Scroll(f64, f64),
}

/// 检查开关的间隔：打开或关闭后最多这么久生效。
const SWITCH_INTERVAL: Duration = Duration::from_millis(100);

/// 在后台线程上监听。`active` 返回当前是否需要监听。
pub fn watch(
    active: impl Fn() -> bool + Send + 'static,
    on_event: impl Fn(PointerEvent) + Send + 'static,
) -> std::io::Result<()> {
    std::thread::Builder::new().name("att-pointer".into()).spawn(move || platform::run(active, on_event)).map(|_| ())
}

/// 光标的全局坐标。
pub fn position() -> Option<(f64, f64)> {
    platform::position()
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Gesture, PointerEvent, SWITCH_INTERVAL};
    use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop};
    use core_graphics::event::{
        CGEvent, CGEventFlags, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
        CallbackResult, EventField,
    };
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use std::cell::Cell;
    use std::time::Duration;

    pub fn position() -> Option<(f64, f64)> {
        let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
        let point = CGEvent::new(source).ok()?.location();
        Some((point.x, point.y))
    }

    pub fn run(active: impl Fn() -> bool, on_event: impl Fn(PointerEvent)) {
        let mut reported = false;
        loop {
            if !active() {
                std::thread::sleep(SWITCH_INTERVAL);
                continue;
            }
            // 系统会停用回调超时的监听：退出这一轮重建
            let disabled = Cell::new(false);
            let pressed = Cell::new(None::<(f64, f64)>);
            let events = vec![
                CGEventType::LeftMouseDown,
                CGEventType::LeftMouseUp,
                CGEventType::RightMouseDown,
                CGEventType::OtherMouseDown,
                CGEventType::ScrollWheel,
            ];
            let listened = CGEventTap::with_enabled(
                CGEventTapLocation::Session,
                CGEventTapPlacement::TailAppendEventTap,
                CGEventTapOptions::ListenOnly,
                events,
                |_, event_type, event| {
                    let point = event.location();
                    let point = (point.x, point.y);
                    match event_type {
                        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => disabled.set(true),
                        CGEventType::ScrollWheel => on_event(PointerEvent::Scroll(point.0, point.1)),
                        CGEventType::LeftMouseUp => {
                            let clicks = event.get_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE);
                            on_event(PointerEvent::Up(Gesture {
                                from: pressed.take().unwrap_or(point),
                                to: point,
                                clicks: clicks.max(1) as u32,
                                shift: event.get_flags().contains(CGEventFlags::CGEventFlagShift),
                            }));
                        }
                        _ => {
                            if matches!(event_type, CGEventType::LeftMouseDown) {
                                pressed.set(Some(point));
                            }
                            on_event(PointerEvent::Down(point.0, point.1));
                        }
                    }
                    CallbackResult::Keep
                },
                || {
                    while active() && !disabled.get() {
                        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, SWITCH_INTERVAL, false);
                    }
                },
            );
            if listened.is_err() {
                if !std::mem::replace(&mut reported, true) {
                    tracing::warn!("鼠标监听创建失败，划词图标不可用（检查「输入监控」「辅助功能」权限）");
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{Gesture, PointerEvent, SWITCH_INTERVAL};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, GetDoubleClickTime, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_SHIFT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK, SM_SWAPBUTTON,
    };

    /// 读按键的间隔：正常点击按住几十毫秒以上，不会漏
    const POLL: Duration = Duration::from_millis(12);

    pub fn position() -> Option<(f64, f64)> {
        let mut point = POINT { x: 0, y: 0 };
        (unsafe { GetCursorPos(&mut point) } != 0).then_some((f64::from(point.x), f64::from(point.y)))
    }

    fn is_down(vk: u16) -> bool {
        unsafe { (GetAsyncKeyState(i32::from(vk)) as u16 & 0x8000) != 0 }
    }

    pub fn run(active: impl Fn() -> bool, on_event: impl Fn(PointerEvent)) {
        loop {
            if !active() {
                std::thread::sleep(SWITCH_INTERVAL);
                continue;
            }
            // 左右键互换时 GetAsyncKeyState 仍按物理键报
            let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
            let (primary, secondary) = if swapped { (VK_RBUTTON, VK_LBUTTON) } else { (VK_LBUTTON, VK_RBUTTON) };
            let mut was = [is_down(primary), is_down(secondary), is_down(VK_MBUTTON)];
            let mut pressed: Option<(f64, f64)> = None;
            let mut last_click: Option<(Instant, (f64, f64), u32)> = None;
            let mut clicks = 1;
            let mut checked_at = Instant::now();
            loop {
                if checked_at.elapsed() >= SWITCH_INTERVAL {
                    checked_at = Instant::now();
                    if !active() {
                        break;
                    }
                }
                let now = [is_down(primary), is_down(secondary), is_down(VK_MBUTTON)];
                if let Some(point) = position() {
                    if now[0] && !was[0] {
                        clicks = match last_click {
                            Some((at, then, count)) if is_repeat(at, then, point) => count + 1,
                            _ => 1,
                        };
                        last_click = Some((Instant::now(), point, clicks));
                        pressed = Some(point);
                    }
                    if (0..3).any(|index| now[index] && !was[index]) {
                        on_event(PointerEvent::Down(point.0, point.1));
                    }
                    if was[0] && !now[0] {
                        if let Some(from) = pressed.take() {
                            on_event(PointerEvent::Up(Gesture { from, to: point, clicks, shift: is_down(VK_SHIFT) }));
                        }
                    }
                }
                was = now;
                std::thread::sleep(POLL);
            }
        }
    }

    fn is_repeat(at: Instant, then: (f64, f64), now: (f64, f64)) -> bool {
        let (time, width, height) =
            unsafe { (GetDoubleClickTime(), GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
        at.elapsed() <= Duration::from_millis(u64::from(time))
            && (now.0 - then.0).abs() <= f64::from(width)
            && (now.1 - then.1).abs() <= f64::from(height)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub fn run(_: impl Fn() -> bool, _: impl Fn(super::PointerEvent)) {}

    pub fn position() -> Option<(f64, f64)> {
        None
    }
}
