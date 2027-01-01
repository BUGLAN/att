//! 向前台窗口发送键盘事件、读取选区和控制系统静音。
//! Windows 每次重新获取默认输出设备，避免切换耳机后仍操作旧设备。

use att_selection::CopyRoute;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// 给目标窗口留出处理剪贴板变更的时间。
const PASTE_DELAY: Duration = Duration::from_millis(120);
/// 读选区、写入和粘贴共用一把锁，避免另一个助手任务在模拟按键前换掉剪贴板。
static CLIPBOARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// 超时后仍留一段时间收尾，只归还剪贴板，不再接受迟到的文本或补发按键。
const COPY_TIMEOUT: Duration = Duration::from_millis(600);
const COPY_DRAIN: Duration = Duration::from_millis(600);
const COPY_POLL: Duration = Duration::from_millis(12);
static POINTER_DOWN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn notify_pointer_down() {
    POINTER_DOWN.fetch_add(1, Ordering::SeqCst);
}

fn input_generation() -> (u64, u64) {
    (att_hotkey::listener::key_generation(), POINTER_DOWN.load(Ordering::SeqCst))
}

/// 写剪贴板文本。
///
/// 重试几次：Windows 上剪贴板同一时刻只允许一个线程打开，别的程序（含剪贴板监控、历史记录）
/// 正在读写时 `set_text` 会失败；arboard 自己用 NULL owner 打开剪贴板，偶发 1418
/// 「线程没有打开的剪贴板」——失败发生在 `EmptyClipboard` 之后，等于把剪贴板清空了，重试能把内容放回去。
pub(crate) fn write_clipboard(text: &str) -> Result<(), String> {
    write_clipboard_checked(text, || true)
}

pub(crate) fn write_clipboard_checked(text: &str, current: impl FnOnce() -> bool) -> Result<(), String> {
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    if !current() {
        return Err("助手会话已失效，未复制".into());
    }
    write_text(text)
}

fn write_text(text: &str) -> Result<(), String> {
    /// 与 `clipboard_image` 一致：覆盖别的程序短暂占用的窗口
    const ATTEMPTS: usize = 5;
    const INTERVAL: Duration = Duration::from_millis(40);
    // 本应用写入不进剪贴板历史（监控据此跳过）：标记只做一次，重试不重复占用
    crate::clipboard::mark_internal_write(text);
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(INTERVAL);
        }
        let result = arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(text.to_string()));
        match result {
            Ok(()) => {
                crate::clipboard::mark_internal_change();
                return Ok(());
            }
            Err(error) => last = error.to_string(),
        }
    }
    Err(last)
}

/// 由用户明确要求添加当前剪贴板材料时调用，避免读到保管期间的临时选区。
pub(crate) fn current_clipboard_text() -> String {
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    read_clipboard_text().unwrap_or_default()
}

/// 读剪贴板文本（重试理由同 [`write_clipboard`]）；不是文本或读不到时返回 None。
fn read_clipboard_text() -> Option<String> {
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(40));
        }
        match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
            Ok(text) => return Some(text),
            // 剪贴板里不是文本：重试也没用
            Err(arboard::Error::ContentNotAvailable) => return None,
            Err(_) => {}
        }
    }
    None
}

/// 发送结果不确定（超时或部分注入）时也可能已经写入，不可直接返回或再次发送。
enum Dispatch {
    Sent,
    Uncertain(String),
}

const COPY_CHANGED: &str = "目标、按键或剪贴板已变化，已停止读取";
const COPY_EXPIRED: &str = "目标应用未及时完成复制，请重新选择文字";

/// 只等待用户松开修饰键，不模拟抬起或按下用户的物理键。
fn wait_for_modifiers(ready: &impl Fn() -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(300);
    while !att_hotkey::listener::physical_modifiers().is_some_and(|mods| mods.is_empty()) {
        if !ready() || Instant::now() >= deadline {
            return Err("快捷键仍按着或目标已变化，未复制".into());
        }
        std::thread::sleep(COPY_POLL);
    }
    Ok(())
}

/// 只允许明确的系统选区证据授权一次主动复制。自动探测不进入这里。
pub(crate) fn copy_selection_preserving(
    owner: isize,
    target: FocusTarget,
    route: CopyRoute,
) -> Result<Option<String>, String> {
    use att_selection::snapshot::{read_copy, Snapshot};

    if route == CopyRoute::None || target.pid == 0 || target.pid == std::process::id() {
        return Err("无法确认当前控件可安全复制".into());
    }
    let start = input_generation();
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    platform::ensure_typing_ready().map_err(|e| e.replace("自动输入", "读取选中文本"))?;
    let current = || input_generation() == start && foreground_target() == Some(target);
    if !current() {
        return Err(COPY_CHANGED.into());
    }
    #[cfg(windows)]
    platform::validate_windows(owner, target)?;
    let _paused = crate::clipboard::pause_capture();
    let (snapshot, before) =
        Snapshot::capture_for_copy().map_err(|reason| format!("无法保管剪贴板，未读取选区：{reason}"))?;
    let ready = || current() && clipboard_change_count() == Some(before);
    if !ready() {
        return Err(COPY_CHANGED.into());
    }
    let dispatch = platform::dispatch(target, route, &ready)?;
    let deadline = Instant::now() + COPY_TIMEOUT;
    let mut lost_focus = false;
    let copied = loop {
        // 新按键或点击可能是用户自己的复制，即使进程相同也不能借用或放回。
        if input_generation() != start {
            return Err(COPY_CHANGED.into());
        }
        lost_focus |= foreground_target() != Some(target);
        // AppKit 不公开写入进程。失去前台后不能再判定这一代属于本次菜单动作。
        #[cfg(target_os = "macos")]
        if lost_focus {
            return Err(COPY_CHANGED.into());
        }
        let count = clipboard_change_count().ok_or("无法确认剪贴板序号")?;
        if count != before && (att_selection::snapshot::copy_ready() || Instant::now() >= deadline) {
            break read_copy(count, target.pid)?;
        }
        if Instant::now() >= deadline + COPY_DRAIN {
            return Err(match dispatch {
                Dispatch::Sent => COPY_EXPIRED.into(),
                Dispatch::Uncertain(reason) => reason,
            });
        }
        std::thread::sleep(COPY_POLL);
    };
    if input_generation() != start {
        return Err(COPY_CHANGED.into());
    }
    let expired = Instant::now() >= deadline;
    // 读取后再次核对已认领的序号。哪怕后来又复制了完全相同的文字也不覆盖。
    match snapshot.restore_count(copied.count, owner) {
        Ok(Some(restored)) => crate::clipboard::skip_restored_at(before, restored),
        Ok(None) => return Err("读取期间剪贴板有新内容，已保留".into()),
        Err(reason) => return Err(format!("没能放回剪贴板原有的内容：{reason}")),
    }
    if let Dispatch::Uncertain(reason) = dispatch {
        return Err(reason);
    }
    if lost_focus || !current() {
        return Err(COPY_CHANGED.into());
    }
    if expired {
        return Err(COPY_EXPIRED.into());
    }
    Ok(copied.text?.filter(|text| !text.trim().is_empty()))
}

/// 系统剪贴板的换代计数（macOS `NSPasteboard.changeCount` / Windows `GetClipboardSequenceNumber`）：
/// 任何程序写一次剪贴板就变；读取很便宜，不碰剪贴板内容。其他平台返回 `None`。
pub(crate) fn clipboard_change_count() -> Option<i64> {
    att_selection::snapshot::change_count()
}

/// 完整生成后只发一次粘贴。延迟期间用户切到别处、改变选区或复制了别的内容就不粘贴。
pub(crate) fn paste_checked(text: &str, owner: isize, validate: impl Fn() -> bool) -> Result<(), String> {
    const CHANGED: &str = "原窗口、选区或输入位置已变，未写入。请复制结果";
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    platform::ensure_typing_ready()?;
    if text.trim().is_empty() || text.contains('\0') || !validate() {
        return Err(CHANGED.into());
    }
    let _paused = crate::clipboard::pause_capture();
    let before = clipboard_change_count().ok_or(CHANGED)?;
    let snapshot = att_selection::snapshot::Snapshot::capture().map_err(|_| "无法保管剪贴板，未写入")?;
    if clipboard_change_count() != Some(before) {
        return Err("剪贴板内容有变化，未写入".into());
    }
    write_text(text)?;
    let copied = clipboard_change_count().ok_or(CHANGED)?;
    std::thread::sleep(PASTE_DELAY);
    // 快捷键组合尚未松开时不能发送 Ctrl+V，以免触发其他组合键。
    let result = if validate()
        && clipboard_change_count() == Some(copied)
        && att_hotkey::listener::physical_modifiers().is_none_or(|mods| mods.is_empty())
    {
        platform::paste()
    } else {
        Err(CHANGED.into())
    };
    if result.is_ok() {
        // 应用处理粘贴是异步的，防止下一次写入抢先。
        std::thread::sleep(PASTE_DELAY);
        return Ok(());
    }
    if let Some(restored) = snapshot.restore_count(copied, owner).map_err(|_| "未写入，剪贴板恢复失败")? {
        crate::clipboard::skip_restored_at(before, restored);
    }
    result
}

/// 模拟系统粘贴快捷键（阻塞约 200ms，调用方放到阻塞线程）。
pub(crate) fn paste_active() -> Result<(), String> {
    paste_active_to(None)
}

/// 同 [`paste_active`]，但粘贴前确认目标窗口仍是前台。`None` 表示不限制。
pub(crate) fn paste_active_to(target: Option<FocusTarget>) -> Result<(), String> {
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::sleep(PASTE_DELAY);
    if !focus_matches(target) {
        return Err("目标窗口已切换".into());
    }
    platform::paste()
}

/// 输出目标窗口：录音开始时的前台窗口。之后焦点变了就不再把结果打进去。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FocusTarget {
    pid: u32,
    #[cfg(windows)]
    window: usize,
    #[cfg(windows)]
    focus: usize,
}

/// 记录当前前台窗口；平台拿不到时返回 None（不限制输出）。
///
/// macOS 上翻译悬浮窗接收键盘时前台仍是原来的应用，但按键会进悬浮窗，所以这时算本应用。
pub(crate) fn foreground_target() -> Option<FocusTarget> {
    #[cfg(target_os = "macos")]
    if crate::translate::panel::has_focus() {
        return Some(FocusTarget { pid: std::process::id() });
    }
    platform::foreground_target()
}

/// 键盘所在的应用，口径与 [`foreground_target`] 一致。只想知道谁在前台时用 `att_selection::foreground_app`。
pub(crate) fn foreground_app() -> Option<att_selection::AppInfo> {
    #[cfg(target_os = "macos")]
    if crate::translate::panel::has_focus() {
        return Some(att_selection::AppInfo { id: String::new(), name: "落墨".into(), pid: std::process::id() });
    }
    att_selection::foreground_app()
}

/// 当前前台是否仍是 `target`。`None`（没记录目标）时不拦截，保持旧行为。
pub(crate) fn focus_matches(target: Option<FocusTarget>) -> bool {
    target_matches(target, foreground_target())
}

fn target_matches(target: Option<FocusTarget>, current: Option<FocusTarget>) -> bool {
    match target {
        None => true,
        // 录音和普通粘贴仍按前台窗口判断。只有选区复制要求子控件完全相同。
        #[cfg(windows)]
        Some(target) => current.is_some_and(|now| now.window == target.window && now.pid == target.pid),
        #[cfg(not(windows))]
        Some(target) => current == Some(target),
    }
}

/// 模拟键盘输入前的检查（macOS：辅助功能授权）。
pub(crate) fn ensure_typing_ready() -> Result<(), String> {
    platform::ensure_typing_ready()
}

/// 以 Unicode 键盘事件把文本打进焦点窗口（不含换行：换行由调用方走粘贴，见 typing.rs）。
pub(crate) fn type_unicode(text: &str) -> Result<(), String> {
    platform::type_unicode(text)
}

/// 模拟按 `count` 次退格。
pub(crate) fn press_backspace(count: usize) -> Result<(), String> {
    platform::press_backspace(count)
}

/// 查询 / 设置系统输出静音。不支持的平台返回 None。
pub(crate) fn output_muted() -> Option<bool> {
    platform::output_muted()
}

pub(crate) fn set_output_muted(muted: bool) -> bool {
    platform::set_output_muted(muted)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{CopyRoute, Dispatch, FocusTarget, COPY_CHANGED};
    use core_foundation::base::TCFType;
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::CFString;
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, EventField};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use std::process::Command;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: core_foundation::dictionary::CFDictionaryRef) -> bool;
    }

    /// 是否已获「辅助功能」授权；未授权时弹出系统引导（只弹一次，由系统去重）。
    fn accessibility_trusted() -> bool {
        let key = CFString::new("AXTrustedCheckOptionPrompt");
        let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), CFBoolean::true_value().as_CFType())]);
        unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) }
    }

    /// 当前前台应用（PID）；用来把输出限定在录音开始时的那个应用。
    pub fn foreground_target() -> Option<super::FocusTarget> {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        let class = AnyClass::get(c"NSWorkspace")?;
        let workspace: *mut AnyObject = unsafe { msg_send![class, sharedWorkspace] };
        if workspace.is_null() {
            return None;
        }
        let app: *mut AnyObject = unsafe { msg_send![workspace, frontmostApplication] };
        if app.is_null() {
            return None;
        }
        let pid: i32 = unsafe { msg_send![app, processIdentifier] };
        (pid > 0).then_some(FocusTarget { pid: pid as u32 })
    }

    /// 发出一个模拟键盘事件：打上本应用的标记，自己的热键监听据此跳过它（见 att_hotkey::SYNTHETIC_EVENT_TAG）。
    fn post(event: &CGEvent) {
        event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, att_hotkey::SYNTHETIC_EVENT_TAG);
        event.post(CGEventTapLocation::HID);
    }

    pub fn paste() -> Result<(), String> {
        if !accessibility_trusted() {
            return Err("自动粘贴需要「辅助功能」权限：请在 系统设置 → 隐私与安全性 → 辅助功能 中允许本应用（开发态为启动它的终端）".into());
        }
        const KEY_V: u16 = 0x09;
        command_shortcut(KEY_V)
    }

    pub fn dispatch(target: FocusTarget, route: CopyRoute, ready: &impl Fn() -> bool) -> Result<Dispatch, String> {
        match route {
            CopyRoute::Menu => match att_selection::copy_menu(target.pid, ready) {
                Ok(true) => Ok(Dispatch::Sent),
                Ok(false) => Err("复制菜单不可用，未发送按键".into()),
                Err(reason) => Ok(Dispatch::Uncertain(reason)),
            },
            CopyRoute::Shortcut => {
                super::wait_for_modifiers(ready)?;
                if att_selection::probe(None).copy != CopyRoute::Shortcut {
                    return Err(COPY_CHANGED.into());
                }
                const KEY_C: u16 = 0x08;
                let source = event_source()?;
                let down = CGEvent::new_keyboard_event(source.clone(), KEY_C, true).map_err(|_| "创建键盘事件失败")?;
                let up = CGEvent::new_keyboard_event(source, KEY_C, false).map_err(|_| "创建键盘事件失败")?;
                if !ready() || !att_hotkey::listener::physical_modifiers().is_some_and(|mods| mods.is_empty()) {
                    return Err("目标已变化或快捷键仍按着，未复制".into());
                }
                // 只交给原目标进程，避免按下与松开之间切换应用导致事件送错窗口。
                for event in [down, up] {
                    event.set_flags(CGEventFlags::CGEventFlagCommand);
                    event.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, att_hotkey::SYNTHETIC_EVENT_TAG);
                    event.post_to_pid(target.pid as i32);
                }
                Ok(Dispatch::Sent)
            }
            _ => Err("无法确认当前控件可安全复制".into()),
        }
    }

    /// 发一次 ⌘ + 指定键（只带 ⌘：用户仍按着的其他修饰键不掺进来）。
    fn command_shortcut(key: u16) -> Result<(), String> {
        let source =
            CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| "创建键盘事件源失败".to_string())?;
        for down in [true, false] {
            let event =
                CGEvent::new_keyboard_event(source.clone(), key, down).map_err(|_| "创建键盘事件失败".to_string())?;
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            post(&event);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Ok(())
    }

    /// 单个键盘事件携带的 UTF-16 上限：Chromium 系应用超出部分会被截掉。
    const MAX_UNITS_PER_EVENT: usize = 20;
    /// 事件间隔：太密时部分应用会丢字或乱序。
    const TYPE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(6);

    pub fn ensure_typing_ready() -> Result<(), String> {
        if accessibility_trusted() {
            Ok(())
        } else {
            Err("自动输入需要「辅助功能」权限：请在 系统设置 → 隐私与安全性 → 辅助功能 中允许本应用（开发态为启动它的终端）".into())
        }
    }

    fn event_source() -> Result<CGEventSource, String> {
        CGEventSource::new(CGEventSourceStateID::HIDSystemState).map_err(|_| "创建键盘事件源失败".to_string())
    }

    /// 只发按下事件携带文本；修饰键清零，避免与仍按着的快捷键组合成命令。
    fn post_units(source: &CGEventSource, units: &[u16]) -> Result<(), String> {
        let down = CGEvent::new_keyboard_event(source.clone(), 0, true).map_err(|_| "创建键盘事件失败".to_string())?;
        down.set_flags(CGEventFlags::CGEventFlagNull);
        down.set_string_from_utf16_unchecked(units);
        post(&down);
        let up = CGEvent::new_keyboard_event(source.clone(), 0, false).map_err(|_| "创建键盘事件失败".to_string())?;
        up.set_flags(CGEventFlags::CGEventFlagNull);
        post(&up);
        std::thread::sleep(TYPE_INTERVAL);
        Ok(())
    }

    pub fn type_unicode(text: &str) -> Result<(), String> {
        let source = event_source()?;
        let mut units: Vec<u16> = Vec::with_capacity(MAX_UNITS_PER_EVENT);
        let mut buf = [0u16; 2];
        for ch in text.chars() {
            let encoded = ch.encode_utf16(&mut buf);
            // 按字符切块，不把代理对拆到两个事件里
            if units.len() + encoded.len() > MAX_UNITS_PER_EVENT {
                post_units(&source, &units)?;
                units.clear();
            }
            units.extend_from_slice(encoded);
        }
        if !units.is_empty() {
            post_units(&source, &units)?;
        }
        Ok(())
    }

    pub fn press_backspace(count: usize) -> Result<(), String> {
        const KEY_DELETE: u16 = 0x33;
        let source = event_source()?;
        for _ in 0..count {
            for down in [true, false] {
                let event = CGEvent::new_keyboard_event(source.clone(), KEY_DELETE, down)
                    .map_err(|_| "创建键盘事件失败".to_string())?;
                event.set_flags(CGEventFlags::CGEventFlagNull);
                post(&event);
            }
            std::thread::sleep(TYPE_INTERVAL);
        }
        Ok(())
    }

    fn osascript(script: &str) -> Option<String> {
        let output = Command::new("osascript").args(["-e", script]).output().ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    pub fn output_muted() -> Option<bool> {
        osascript("output muted of (get volume settings)").map(|s| s == "true")
    }

    pub fn set_output_muted(muted: bool) -> bool {
        osascript(&format!("set volume output muted {muted}")).is_some()
    }
}

#[cfg(windows)]
mod platform {
    use super::{CopyRoute, Dispatch, FocusTarget, COPY_CHANGED};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VK_BACK, VK_C, VK_CONTROL, VK_INSERT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, SendMessageTimeoutW, GUITHREADINFO,
        GUI_INMENUMODE, GUI_INMOVESIZE, GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT,
        WM_COPY, WM_NULL,
    };

    fn pid_of(hwnd: HWND) -> u32 {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        pid
    }

    pub fn foreground_target() -> Option<FocusTarget> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_null() {
            return None;
        }
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let focus = if unsafe { GetGUIThreadInfo(0, &mut gui) } != 0
            && gui.hwndActive == hwnd
            && gui.flags & (GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE) == 0
        {
            gui.hwndFocus as usize
        } else {
            0
        };
        Some(FocusTarget { pid: pid_of(hwnd), window: hwnd as usize, focus })
    }

    pub fn validate_windows(owner: isize, target: FocusTarget) -> Result<(), String> {
        if owner == 0 || pid_of(owner as HWND) != std::process::id() {
            return Err("无法确认还原剪贴板所需的窗口".into());
        }
        if target.focus == 0 || pid_of(target.focus as HWND) != target.pid {
            return Err("无法确认目标窗口的输入焦点".into());
        }
        Ok(())
    }

    fn key(vk: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: (if up { KEYEVENTF_KEYUP } else { 0 })
                        | (if vk == VK_INSERT { KEYEVENTF_EXTENDEDKEY } else { 0 }),
                    time: 0,
                    // 自己的热键监听据此跳过（粘贴的 Ctrl 不能让按住的快捷键被判成松开）
                    dwExtraInfo: att_hotkey::SYNTHETIC_EVENT_TAG as usize,
                },
            },
        }
    }

    pub fn paste() -> Result<(), String> {
        const VK_V: u16 = 0x56;
        control_shortcut(VK_V).map_err(|_| "模拟粘贴失败（SendInput 被拦截）".into())
    }

    fn send_message(focus: usize, message: u32) -> bool {
        // WM_COPY 的消息结果是 0；SendMessageTimeout 的返回值才表示送达情况。
        unsafe {
            SendMessageTimeoutW(
                focus as HWND,
                message,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                250,
                std::ptr::null_mut(),
            ) != 0
        }
    }

    pub fn dispatch(target: FocusTarget, route: CopyRoute, ready: &impl Fn() -> bool) -> Result<Dispatch, String> {
        match route {
            CopyRoute::StandardEdit => {
                // 仅标准 Edit / RichEdit，且再次确认非密码、EM_GETSEL 非空和同一焦点。
                if att_selection::standard_edit_focus() != Some(target.focus) || !ready() {
                    return Err(COPY_CHANGED.into());
                }
                if send_message(target.focus, WM_COPY) {
                    Ok(Dispatch::Sent)
                } else {
                    Ok(Dispatch::Uncertain("目标编辑框复制超时或被拦截".into()))
                }
            }
            CopyRoute::Shortcut => {
                super::wait_for_modifiers(ready)?;
                for vk in [VK_INSERT, VK_C] {
                    // 每次发送前重新核验 UIA 的非空文本选区、目标响应能力和物理键态。
                    if att_selection::probe(None).copy != CopyRoute::Shortcut
                        || !send_message(target.focus, WM_NULL)
                        || !keys_idle()
                        || !ready()
                    {
                        return Err("无法确认文本选区或存在输入冲突，未发送复制快捷键".into());
                    }
                    match send_copy(vk) {
                        Some(dispatch) => return Ok(dispatch),
                        // 仅零个事件插入才不存在迟到的 Ctrl+Insert。已送达后绝不因无文本再次注入。
                        None => continue,
                    }
                }
                Err("模拟复制被系统拦截".into())
            }
            _ => Err("无法确认当前控件可安全复制".into()),
        }
    }

    fn keys_idle() -> bool {
        att_hotkey::listener::physical_modifiers().is_some_and(|mods| mods.is_empty())
            && !(1..=254).any(|vk| unsafe { GetAsyncKeyState(vk) } < 0)
    }

    /// 部分注入也可能已触发复制。尽力只释放本次按下的键，然后走等待和恢复流程。
    fn send_copy(vk: u16) -> Option<Dispatch> {
        att_hotkey::begin_synthetic();
        let result = inject_copy(vk, |events| unsafe {
            SendInput(events.len() as u32, events.as_ptr(), std::mem::size_of::<INPUT>() as i32)
        });
        att_hotkey::end_synthetic();
        result
    }

    fn inject_copy(vk: u16, mut submit: impl FnMut(&[INPUT]) -> u32) -> Option<Dispatch> {
        let inputs = [key(VK_CONTROL, false), key(vk, false), key(vk, true), key(VK_CONTROL, true)];
        let sent = submit(&inputs);
        let release = match sent {
            1 | 3 => &inputs[3..],
            2 => &inputs[2..],
            _ => &inputs[4..],
        };
        let released = release.is_empty() || submit(release) as usize == release.len();
        match sent {
            0 => None,
            4 => Some(Dispatch::Sent),
            _ if released => Some(Dispatch::Uncertain("复制按键只送达一部分".into())),
            _ => Some(Dispatch::Uncertain("复制按键未完全释放，请按下再松开 Ctrl 和复制键".into())),
        }
    }

    fn control_shortcut(vk: u16) -> Result<(), ()> {
        let inputs = [key(VK_CONTROL, false), key(vk, false), key(vk, true), key(VK_CONTROL, true)];
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(());
        }
        Ok(())
    }

    fn unicode(unit: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: att_hotkey::SYNTHETIC_EVENT_TAG as usize,
                },
            },
        }
    }

    fn send(inputs: &[INPUT]) -> Result<(), String> {
        // 分批发送：单次过长时部分应用会丢字
        for batch in inputs.chunks(64) {
            let sent = unsafe { SendInput(batch.len() as u32, batch.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
            if sent as usize != batch.len() {
                return Err("模拟输入失败（SendInput 被拦截）".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(6));
        }
        Ok(())
    }

    pub fn ensure_typing_ready() -> Result<(), String> {
        Ok(())
    }

    pub fn type_unicode(text: &str) -> Result<(), String> {
        let inputs: Vec<INPUT> =
            text.encode_utf16().flat_map(|unit| [unicode(unit, false), unicode(unit, true)]).collect();
        send(&inputs)
    }

    pub fn press_backspace(count: usize) -> Result<(), String> {
        let inputs: Vec<INPUT> = (0..count).flat_map(|_| [key(VK_BACK, false), key(VK_BACK, true)]).collect();
        send(&inputs)
    }

    /// 当前默认输出设备的音量控制（COM 在调用线程按需初始化，调用方都在阻塞线程里）。
    fn endpoint_volume() -> Option<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume> {
        use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
        unsafe {
            // 已初始化（S_FALSE / RPC_E_CHANGED_MODE）都不影响后续调用
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            device.Activate(CLSCTX_ALL, None).ok()
        }
    }

    pub fn output_muted() -> Option<bool> {
        let volume = endpoint_volume()?;
        unsafe { volume.GetMute().ok().map(|muted| muted.as_bool()) }
    }

    pub fn set_output_muted(muted: bool) -> bool {
        let Some(volume) = endpoint_volume() else { return false };
        unsafe { volume.SetMute(muted, std::ptr::null()).is_ok() }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn 只有零个事件送达才允许换复制键() {
            for sent in 0..=4 {
                let mut batches = Vec::new();
                let result = inject_copy(VK_INSERT, |events| {
                    let keys: Vec<_> = events
                        .iter()
                        .map(|event| unsafe {
                            let key = event.Anonymous.ki;
                            assert_eq!(key.dwExtraInfo, att_hotkey::SYNTHETIC_EVENT_TAG as usize);
                            assert_eq!(key.dwFlags & KEYEVENTF_EXTENDEDKEY != 0, key.wVk == VK_INSERT);
                            (key.wVk, key.dwFlags & KEYEVENTF_KEYUP != 0)
                        })
                        .collect();
                    batches.push(keys);
                    if batches.len() == 1 {
                        sent
                    } else {
                        events.len() as u32
                    }
                });
                assert_eq!(result.is_none(), sent == 0);
                assert_eq!(matches!(result, Some(Dispatch::Sent)), sent == 4);
                assert_eq!(
                    batches[0],
                    [(VK_CONTROL, false), (VK_INSERT, false), (VK_INSERT, true), (VK_CONTROL, true)]
                );
                match sent {
                    1 | 3 => assert_eq!(batches[1], [(VK_CONTROL, true)]),
                    2 => assert_eq!(batches[1], [(VK_INSERT, true), (VK_CONTROL, true)]),
                    _ => assert_eq!(batches.len(), 1),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{target_matches, FocusTarget};

    fn target(pid: u32) -> FocusTarget {
        FocusTarget {
            pid,
            #[cfg(windows)]
            window: pid as usize,
            #[cfg(windows)]
            focus: pid as usize,
        }
    }

    #[test]
    fn 无复制授权直接拒绝() {
        assert!(super::copy_selection_preserving(0, target(7), att_selection::CopyRoute::None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn 选区焦点比普通粘贴要求更严() {
        let original = target(7);
        let changed = FocusTarget { focus: 8, ..original };
        assert_ne!(original, changed);
        assert!(target_matches(Some(original), Some(changed)));
    }

    #[test]
    fn 焦点目标未记录时保持旧行为() {
        assert!(target_matches(None, Some(target(7))));
        assert!(target_matches(None, None));
    }

    #[test]
    fn 焦点目标记录后必须仍是同一窗口() {
        assert!(target_matches(Some(target(7)), Some(target(7))));
        assert!(!target_matches(Some(target(7)), Some(target(8))));
        assert!(!target_matches(Some(target(7)), None));
    }

    #[test]
    fn 焦点目标不匹配时粘贴直接放弃() {
        let error = super::paste_active_to(Some(target(u32::MAX))).unwrap_err();
        assert_eq!(error, "目标窗口已切换");
    }
}
