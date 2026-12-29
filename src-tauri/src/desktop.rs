//! 向前台窗口发送键盘事件、读取选区和控制系统静音。
//! Windows 每次重新获取默认输出设备，避免切换耳机后仍操作旧设备。

use std::time::{Duration, Instant};

/// 给目标窗口留出处理剪贴板变更的时间。
const PASTE_DELAY: Duration = Duration::from_millis(120);
/// 读选区、写入和粘贴共用一把锁，避免另一个助手任务在模拟按键前换掉剪贴板。
static CLIPBOARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// 模拟复制后等前台应用写剪贴板的上限；到点剪贴板没换代 = 没有选中内容（或该应用不支持复制）。
const COPY_TIMEOUT: Duration = Duration::from_millis(600);
const COPY_POLL: Duration = Duration::from_millis(20);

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

/// 主动取选区：模拟复制，读完把用户剪贴板原样放回（允许快捷键仍被按住）。
/// 先完整保管原内容，保管不全就报错、不去复制；读完只在剪贴板
/// 仍是这次复制的内容时才放回，期间用户自己复制了别的东西就不动它。整个过程剪贴板监控暂停，不进历史。
/// 返回 `Ok(None)`：没有选中文字。
pub(crate) fn copy_selection_preserving(owner: isize, target: FocusTarget) -> Result<Option<String>, String> {
    use att_selection::snapshot::{is_whole_line_copy, Snapshot};
    let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    platform::ensure_typing_ready().map_err(|e| e.replace("自动输入", "读取选中文本"))?;
    let _paused = crate::clipboard::pause_capture();
    let snapshot =
        Snapshot::capture().map_err(|reason| format!("无法保留剪贴板里原有的内容，已放弃读取选区：{reason}"))?;
    let before = platform::clipboard_change_count().ok_or("当前平台暂不支持读取选中文本")?;
    if !focus_matches(Some(target)) {
        return Err("读取时目标窗口已切换".into());
    }
    platform::copy_while_shortcut_held()?;
    let deadline = Instant::now() + COPY_TIMEOUT;
    // 有的应用分两步写（先清空再放内容）：内容还空着就继续等。读到文字马上结束，把占用剪贴板的时间压到最短——
    // 之后再出现的写入是用户自己的复制，不能当成这次复制的后续
    let (copied, text) = loop {
        std::thread::sleep(COPY_POLL);
        let count = platform::clipboard_change_count().unwrap_or(before);
        let text = if count == before { None } else { read_clipboard_text() };
        let steady = platform::clipboard_change_count() == Some(count);
        if (steady && text.is_some()) || Instant::now() >= deadline {
            break (count, text);
        }
    };
    if copied == before {
        return Ok(None);
    }
    let text = text.filter(|text| !text.trim().is_empty() && !is_whole_line_copy());
    match snapshot.restore(copied, owner) {
        Ok(true) => crate::clipboard::skip_restored(before),
        Ok(false) => tracing::info!("读取选区期间剪贴板有新内容，不放回旧内容"),
        Err(reason) => return Err(format!("没能放回剪贴板原有的内容：{reason}")),
    }
    Ok(text)
}

/// 系统剪贴板的换代计数（macOS `NSPasteboard.changeCount` / Windows `GetClipboardSequenceNumber`）：
/// 任何程序写一次剪贴板就变；读取很便宜，不碰剪贴板内容。其他平台返回 `None`。
pub(crate) fn clipboard_change_count() -> Option<i64> {
    platform::clipboard_change_count()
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
    if snapshot.restore(copied, owner).map_err(|_| "未写入，剪贴板恢复失败")? {
        crate::clipboard::skip_restored(before);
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
pub(crate) struct FocusTarget(u64);

/// 记录当前前台窗口；平台拿不到时返回 None（不限制输出）。
pub(crate) fn foreground_target() -> Option<FocusTarget> {
    platform::foreground_target()
}

/// 当前前台是否仍是 `target`。`None`（没记录目标）时不拦截，保持旧行为。
pub(crate) fn focus_matches(target: Option<FocusTarget>) -> bool {
    target_matches(target, platform::foreground_target())
}

fn target_matches(target: Option<FocusTarget>, current: Option<FocusTarget>) -> bool {
    match target {
        None => true,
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
        (pid > 0).then_some(super::FocusTarget(pid as u64))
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

    pub fn copy() -> Result<(), String> {
        const KEY_C: u16 = 0x08;
        command_shortcut(KEY_C)
    }

    pub fn copy_while_shortcut_held() -> Result<(), String> {
        // CGEvent 的 flags 已只带 Command，不受用户仍按着的 ⌃ / ⌥ / ⇧ 影响
        copy()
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

    /// 系统剪贴板的换代计数（NSPasteboard.changeCount）：任何应用写一次剪贴板就加一。
    pub fn clipboard_change_count() -> Option<i64> {
        use objc2::msg_send;
        use objc2::runtime::{AnyClass, AnyObject};
        let class = AnyClass::get(c"NSPasteboard")?;
        let board: *mut AnyObject = unsafe { msg_send![class, generalPasteboard] };
        if board.is_null() {
            return None;
        }
        let count: isize = unsafe { msg_send![board, changeCount] };
        Some(count as i64)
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
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        VK_BACK, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    /// 当前前台窗口句柄；用来把输出限定在录音开始时的那个窗口。
    pub fn foreground_target() -> Option<super::FocusTarget> {
        let hwnd = unsafe { GetForegroundWindow() };
        (!hwnd.is_null()).then_some(super::FocusTarget(hwnd as usize as u64))
    }

    fn key(vk: u16, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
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

    pub fn copy_while_shortcut_held() -> Result<(), String> {
        const VK_C: u16 = 0x43;
        // 必须按左右键分别判断、分别恢复：若同时给没按下的另一颗 Win 送 keydown，
        // 之后没有对应的物理 keyup，会让那颗键一直卡在按下状态。
        let modifiers: Vec<u16> =
            [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN]
                .into_iter()
                .filter(|vk| is_down(*vk))
                .collect();

        att_hotkey::begin_synthetic();
        let released = send_modifiers(&modifiers, true);
        if !modifiers.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        let copied = if released.is_ok() { control_shortcut(VK_C) } else { Err(()) };
        if !modifiers.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(12));
            // 物理键仍按着；恢复按键状态，避免录音结束后修饰键在系统中变成「已松开」
            let restore: Vec<u16> =
                modifiers.iter().copied().filter(|vk| !att_hotkey::synthetic_modifier_released(*vk)).collect();
            let restored = send_modifiers(&restore, false);
            att_hotkey::end_synthetic();
            released.map_err(|_| "暂时释放修饰键失败（SendInput 被拦截）".to_string())?;
            copied.map_err(|_| "模拟复制失败（SendInput 被拦截）".to_string())?;
            restored.map_err(|_| "恢复修饰键失败（SendInput 被拦截）".to_string())?;
        } else {
            att_hotkey::end_synthetic();
            released.map_err(|_| "模拟复制失败（SendInput 被拦截）".to_string())?;
            copied.map_err(|_| "模拟复制失败（SendInput 被拦截）".to_string())?;
        }
        Ok(())
    }

    fn is_down(vk: u16) -> bool {
        unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
    }

    fn send_modifiers(keys: &[u16], up: bool) -> Result<(), ()> {
        if keys.is_empty() {
            return Ok(());
        }
        let inputs: Vec<INPUT> = keys.iter().map(|vk| key(*vk, up)).collect();
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        (sent as usize == inputs.len()).then_some(()).ok_or(())
    }

    fn control_shortcut(vk: u16) -> Result<(), ()> {
        let inputs = [key(VK_CONTROL, false), key(vk, false), key(vk, true), key(VK_CONTROL, true)];
        let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(());
        }
        Ok(())
    }

    /// 系统剪贴板的换代计数：任何程序写一次剪贴板就加一。
    pub fn clipboard_change_count() -> Option<i64> {
        let count = unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
        Some(count as i64)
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
}

#[cfg(test)]
mod tests {
    use super::{target_matches, FocusTarget};

    #[test]
    fn 焦点目标未记录时保持旧行为() {
        assert!(target_matches(None, Some(FocusTarget(7))));
        assert!(target_matches(None, None));
    }

    #[test]
    fn 焦点目标记录后必须仍是同一窗口() {
        assert!(target_matches(Some(FocusTarget(7)), Some(FocusTarget(7))));
        assert!(!target_matches(Some(FocusTarget(7)), Some(FocusTarget(8))));
        assert!(!target_matches(Some(FocusTarget(7)), None));
    }

    #[test]
    fn 焦点目标不匹配时粘贴直接放弃() {
        let error = super::paste_active_to(Some(FocusTarget(u64::MAX))).unwrap_err();
        assert_eq!(error, "目标窗口已切换");
    }
}
