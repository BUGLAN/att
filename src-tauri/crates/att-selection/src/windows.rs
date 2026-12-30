//! Windows：通过 UI Automation 读取前台应用的选区。
//!
//! 坐标是物理像素（进程按显示器感知 DPI），与窗口摆放用的坐标一致。
//! 仅查询 UIA / LegacyIAccessible / MSAA 明确给出的选区，不读取整个文档或控件值。

mod events;
mod legacy;
mod target;
pub use target::standard_edit_focus;
use target::Target;

use crate::geometry::{Area, Rect};
use crate::{AppInfo, CopyRoute, Hint, Method, Probe, Reading};
use std::collections::HashSet;
use std::sync::{
    mpsc::{sync_channel, SyncSender},
    LazyLock,
};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::{E_ACCESSDENIED, POINT, RPC_E_ACCESS_DENIED};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTreeWalker, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, UIA_ButtonControlTypeId,
    UIA_CheckBoxControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_ImageControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
    UIA_SliderControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TextPatternId,
    UIA_TreeItemControlTypeId, UIA_CONTROLTYPE_ID,
};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowTextLengthW, GetWindowThreadProcessId,
    IsWindowVisible, GW_OWNER,
};

/// 目标应用无响应时最多等这么久（毫秒）。
const UIA_TIMEOUT_MS: u32 = 600;
const ANCESTORS: usize = 6;

/// 终端类窗口：没有选中文字时 Ctrl+C 会中断正在跑的程序，绝不模拟复制。
const TERMINAL_CLASSES: [&str; 6] = [
    "ConsoleWindowClass",
    "CASCADIA_HOSTING_WINDOW_CLASS",
    "mintty",
    "PuTTY",
    "VirtualConsoleClass",
    "org.wezfurlong.wezterm",
];

fn wide_text(read: impl FnOnce(&mut [u16]) -> i32) -> String {
    let mut buffer = [0u16; 260];
    let length = read(&mut buffer).max(0) as usize;
    String::from_utf16_lossy(&buffer[..length.min(buffer.len())])
}

fn class_of(hwnd: HWND) -> String {
    wide_text(|buffer| unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) })
}

fn pid_of(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

/// 进程的可执行文件名：标识用小写全名（`chrome.exe`），展示名去掉扩展名。
fn app_of(pid: u32) -> Option<AppInfo> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    let ok = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);
        CloseHandle(process);
        ok
    };
    if ok == 0 {
        return None;
    }
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
    let id = path.file_name()?.to_string_lossy().to_lowercase();
    let name = path.file_stem()?.to_string_lossy().into_owned();
    Some(AppInfo { id, name, pid })
}

pub fn foreground_app() -> Option<AppInfo> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return None;
    }
    let pid = pid_of(hwnd);
    // 取不到可执行文件名（权限更高的进程）时仍要能判断「前台换了应用」
    app_of(pid).or(Some(AppInfo { id: String::new(), name: String::new(), pid }))
}

pub fn running_apps() -> Vec<AppInfo> {
    unsafe extern "system" fn collect(hwnd: HWND, pids: LPARAM) -> BOOL {
        let pids = &mut *(pids as *mut HashSet<u32>);
        if IsWindowVisible(hwnd) != 0 && GetWindowTextLengthW(hwnd) > 0 && GetWindow(hwnd, GW_OWNER).is_null() {
            pids.insert(pid_of(hwnd));
        }
        1
    }
    let mut pids: HashSet<u32> = HashSet::new();
    unsafe { EnumWindows(Some(collect), &mut pids as *mut _ as LPARAM) };
    pids.into_iter().filter_map(app_of).collect()
}

fn automation() -> windows::core::Result<IUIAutomation> {
    unsafe {
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        if let Ok(tunable) = automation.cast::<IUIAutomation2>() {
            let _ = tunable.SetConnectionTimeout(UIA_TIMEOUT_MS);
            let _ = tunable.SetTransactionTimeout(UIA_TIMEOUT_MS);
        }
        Ok(automation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    Sensitive,
    Unavailable,
}

type Check<T> = Result<T, Block>;

/// 不支持某个模式时可尝试下一层。权限拒绝不能绕道其他接口。
fn optional<T>(value: windows::core::Result<T>) -> Check<Option<T>> {
    match value {
        Ok(v) => Ok(Some(v)),
        Err(error) if matches!(error.code(), E_ACCESSDENIED | RPC_E_ACCESS_DENIED) => Err(Block::Sensitive),
        Err(_) => Ok(None),
    }
}

impl Block {
    fn probe(self) -> Probe {
        let (reading, hint) = match self {
            Self::Sensitive => (Reading::Protected, Hint::Sensitive),
            Self::Unavailable => (Reading::Unsupported { try_copy: false }, Hint::Unknown),
        };
        Probe { reading, hint, copy: CopyRoute::None, method: Method::None }
    }
}

#[derive(Default)]
struct Found {
    selection: Option<(String, Option<Area>, Method)>,
    supported: bool,
    text: bool,
    object: bool,
    terminal: bool,
    shortcut: bool,
    edit: Option<bool>,
    watch: Option<IUIAutomationElement>,
}

fn control_hint(role: Option<UIA_CONTROLTYPE_ID>) -> Hint {
    let Some(role) = role else { return Hint::Unknown };
    if [UIA_EditControlTypeId, UIA_TextControlTypeId, UIA_DocumentControlTypeId].contains(&role) {
        Hint::Text
    } else if [
        UIA_ButtonControlTypeId,
        UIA_CheckBoxControlTypeId,
        UIA_ImageControlTypeId,
        UIA_ListItemControlTypeId,
        UIA_MenuItemControlTypeId,
        UIA_RadioButtonControlTypeId,
        UIA_ScrollBarControlTypeId,
        UIA_SliderControlTypeId,
        UIA_TabItemControlTypeId,
        UIA_TreeItemControlTypeId,
    ]
    .contains(&role)
    {
        Hint::NonText
    } else {
        Hint::Unknown
    }
}

impl Found {
    fn finish(self) -> Probe {
        if let Some((text, area, method)) = self.selection {
            return Probe {
                reading: Reading::Selected { text, area, block: None },
                hint: Hint::Text,
                copy: CopyRoute::None,
                method,
            };
        }
        let (hint, copy) = if self.object {
            (Hint::NonText, CopyRoute::None)
        } else if self.terminal {
            (Hint::Unknown, CopyRoute::None)
        } else if let Some(selected) = self.edit {
            (Hint::Text, if selected { CopyRoute::StandardEdit } else { CopyRoute::None })
        } else if self.shortcut {
            (Hint::Text, CopyRoute::Shortcut)
        } else if self.text || self.supported {
            (Hint::Text, CopyRoute::None)
        } else {
            (Hint::Unknown, CopyRoute::None)
        };
        let try_copy = copy != CopyRoute::None;
        let reading = if self.supported || self.edit.is_some() {
            Reading::Empty { try_copy }
        } else {
            Reading::Unsupported { try_copy }
        };
        Probe { reading, hint, copy, method: Method::None }
    }
}

struct Request {
    target: Target,
    at: Option<(f64, f64)>,
    deadline: Instant,
    reply: SyncSender<Probe>,
}

// 每个进程只开一条 MTA 线程。MSAA 提供方可能无响应，限长队列防止堆积请求或泄漏线程。
static WORKER: LazyLock<SyncSender<Request>> = LazyLock::new(|| {
    let (tx, rx) = sync_channel::<Request>(1);
    let _ = std::thread::Builder::new().name("selection-mta".into()).spawn(move || {
        let Ok(()) = (unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }).ok() else { return };
        for request in rx {
            // 事件订阅与 UIA 实例的生命周期均不跨请求。
            let result = request.validate().and_then(|_| request.run(optional(automation())?.as_ref()));
            let _ = request.reply.send(result.unwrap_or_else(Block::probe));
        }
        unsafe { CoUninitialize() };
    });
    tx
});

pub fn probe(at: Option<(f64, f64)>) -> Probe {
    let target = match Target::current() {
        Ok(t) => t,
        Err(e) => return e.probe(),
    };
    let (reply, rx) = sync_channel(1);
    let deadline = Instant::now() + Duration::from_millis(950);
    if WORKER.try_send(Request { target, at, deadline, reply }).is_ok() {
        if let Ok(result) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            return match Target::current() {
                Ok(now) if now == target => result,
                Err(reason) => reason.probe(),
                _ => Block::Unavailable.probe(),
            };
        }
    }
    Block::Unavailable.probe()
}

impl Request {
    fn validate(&self) -> Check<()> {
        if Instant::now() >= self.deadline || Target::current()? != self.target {
            return Err(Block::Unavailable);
        }
        Ok(())
    }

    fn run(&self, ui: Option<&IUIAutomation>) -> Check<Probe> {
        // 有些控件在首次请求后才建立辅助功能树，另一些在鼠标松开后异步提交选区。
        for delay in [65, 120, 0] {
            self.validate()?;
            let mut found = Found { edit: self.target.edit()?, terminal: self.target.terminal(), ..Found::default() };
            if let Some(ui) = ui {
                self.search_ui(ui, &mut found)?;
            }
            if found.selection.is_none() {
                self.validate()?;
                legacy::from_window(self.target, &mut found)?;
            }
            if delay == 0 || found.selection.is_some() || found.object || found.edit == Some(false) {
                // 同一个 HWND 可托管多个虚拟编辑器，快捷键还要核对实际的 UIA 焦点。
                if found.shortcut && found.selection.is_none() {
                    if let (Some(ui), Some(watched)) = (ui, found.watch.as_ref()) {
                        unsafe {
                            let current = optional(ui.GetFocusedElement())?.ok_or(Block::Unavailable)?;
                            found.shortcut =
                                optional(ui.CompareElements(&current, watched))?.is_some_and(|v| v.as_bool());
                        }
                    }
                }
                return Ok(found.finish());
            }
            self.validate()?;
            let delay = Duration::from_millis(delay);
            if let (Some(ui), Some(element)) = (ui, found.watch.as_ref()) {
                events::wait(ui, element, delay)?;
            } else {
                std::thread::sleep(delay);
            }
        }
        Err(Block::Unavailable)
    }

    fn search_ui(&self, ui: &IUIAutomation, found: &mut Found) -> Check<()> {
        unsafe {
            let walker = optional(ui.RawViewWalker())?;
            if let Some(focused) = optional(ui.GetFocusedElement())? {
                self.search(walker.as_ref(), focused, true, found)?;
            }
            if let Some((x, y)) = self.at.filter(|_| found.selection.is_none()) {
                let point = POINT { x: x as i32, y: y as i32 };
                if self.target.hit(point.x, point.y) {
                    if let Some(hit) = optional(ui.ElementFromPoint(point))? {
                        self.search(walker.as_ref(), hit, false, found)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// 只在同一前台窗口内向上查找。命中元素和祖先都不能代替焦点控件授权快捷键。
    fn search(
        &self,
        walker: Option<&IUIAutomationTreeWalker>,
        start: IUIAutomationElement,
        focus: bool,
        found: &mut Found,
    ) -> Check<()> {
        let mut current = Some(start);
        for level in 0..ANCESTORS {
            let Some(element) = current else { break };
            self.validate()?;
            let leaf = level == 0;
            unsafe {
                if optional(element.CurrentProcessId())? != Some(self.target.pid as i32) {
                    if leaf && focus {
                        return Err(Block::Unavailable);
                    }
                    break;
                }
                let hwnd = optional(element.CurrentNativeWindowHandle())?.unwrap_or_default().0;
                if !hwnd.is_null() && !self.target.owns(hwnd) {
                    if leaf && focus {
                        return Err(Block::Unavailable);
                    }
                    break;
                }
                let Some(password) = optional(element.CurrentIsPassword())? else { return Err(Block::Unavailable) };
                if password.as_bool() {
                    return Err(Block::Sensitive);
                }
                let legacy = legacy::pattern(&element, leaf, found)?;
                let role = optional(element.CurrentControlType())?;
                if leaf {
                    let hint = control_hint(role);
                    found.object |= hint == Hint::NonText;
                    found.text |= hint == Hint::Text;
                }
                let class = optional(element.CurrentClassName())?;
                found.terminal |= class.as_ref().is_some_and(|s| s.to_string().to_ascii_lowercase().contains("xterm"));
                if let Some(pattern) =
                    optional(element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId))?
                {
                    found.supported = true;
                    let unreadable = selection_of(&pattern, found)?;
                    if leaf && focus {
                        found.watch = Some(element.clone());
                        found.shortcut = unreadable
                            && self.target.focus != 0
                            && (hwnd.is_null() || hwnd as usize == self.target.focus)
                            && class.is_some_and(|s| !s.is_empty())
                            && role.is_some_and(|r| [UIA_EditControlTypeId, UIA_DocumentControlTypeId].contains(&r))
                            && optional(element.CurrentHasKeyboardFocus())?.is_some_and(|v| v.as_bool())
                            && optional(element.CurrentIsEnabled())?.is_some_and(|v| v.as_bool());
                    }
                }
                if let Some(legacy) = legacy.filter(|_| found.selection.is_none() && leaf) {
                    legacy::read(&legacy, found)?;
                }
                if found.selection.is_some() || hwnd as usize == self.target.window {
                    break;
                }
                let Some(walker) = walker else { break };
                current = optional(walker.GetParentElement(&element))?;
            }
        }
        Ok(())
    }
}

/// 返回是否有明确非折叠、却取不到文字的范围。空白、对象占位符和插入点均不能授权快捷键。
fn selection_of(pattern: &IUIAutomationTextPattern, found: &mut Found) -> Check<bool> {
    let Some(ranges) = optional(unsafe { pattern.GetSelection() })? else { return Ok(false) };
    let count = optional(unsafe { ranges.Length() })?.unwrap_or_default();
    let mut texts = Vec::new();
    let mut lines = Vec::new();
    let mut unreadable = false;
    for index in 0..count {
        unsafe {
            let Some(range) = optional(ranges.GetElement(index))? else { continue };
            let text = optional(range.GetText(-1))?.unwrap_or_default().to_string();
            if text.is_empty() {
                unreadable |= optional(range.CompareEndpoints(
                    TextPatternRangeEndpoint_Start,
                    &range,
                    TextPatternRangeEndpoint_End,
                ))?
                .is_some_and(|n| n < 0);
                continue;
            }
            if text.contains('\u{fffc}') && text.chars().all(|c| c == '\u{fffc}' || c.is_whitespace()) {
                found.object = true;
                continue;
            }
            texts.push(text.replace('\u{fffc}', ""));
            if let Some(array) = optional(range.GetBoundingRectangles())? {
                lines.extend(take_rects(array));
            }
        }
    }
    let text = texts.join("\n");
    if !text.trim().is_empty() {
        let area = lines
            .last()
            .copied()
            .map(|end| Area { bounds: lines.iter().skip(1).fold(lines[0], |all, line| all.union(line)), end });
        found.selection = Some((text, area, Method::Uia));
    }
    Ok(unreadable)
}

/// 每行一个矩形，按 [左, 上, 宽, 高] 平铺在 double 数组里；读完释放数组。
fn take_rects(array: *mut SAFEARRAY) -> Vec<Rect> {
    if array.is_null() {
        return Vec::new();
    }
    let mut rects = Vec::new();
    unsafe {
        if let (Ok(low), Ok(high)) = (SafeArrayGetLBound(array, 1), SafeArrayGetUBound(array, 1)) {
            let mut data = std::ptr::null_mut();
            if high >= low
                && (*array).cbElements as usize == size_of::<f64>()
                && SafeArrayAccessData(array, &mut data).is_ok()
            {
                let values = std::slice::from_raw_parts(data as *const f64, (high as i64 - low as i64 + 1) as usize);
                let lines = values.as_chunks::<4>().0.iter();
                rects.extend(
                    lines.map(|[x, y, width, height]| Rect::new(*x, *y, *width, *height)).filter(Rect::is_usable),
                );
                let _ = SafeArrayUnaccessData(array);
            }
        }
        let _ = SafeArrayDestroy(array);
    }
    rects
}

#[derive(Clone, PartialEq, Eq)]
pub struct EditTarget {
    window: usize,
    pid: u32,
    element: Vec<i32>,
    offset: usize,
}

/// 不能用鼠标下的文本或父容器推断焦点输入框可写，尤其是浏览器、终端内嵌编辑器。
pub fn edit_target(expected: &str) -> Option<EditTarget> {
    use windows::Win32::System::Variant::VT_BOOL;
    use windows::Win32::UI::Accessibility::{
        TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit_Character, UIA_IsReadOnlyAttributeId,
    };
    let window = unsafe { GetForegroundWindow() };
    if window.is_null() || TERMINAL_CLASSES.contains(&class_of(window).as_str()) {
        return None;
    }
    let pid = pid_of(window);
    struct Apartment(bool);
    impl Drop for Apartment {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com = Apartment(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
    let ui = automation().ok()?;
    unsafe {
        let element = ui.GetFocusedElement().ok()?;
        if pid == 0
            || element.CurrentProcessId().ok()? as u32 != pid
            || !element.CurrentHasKeyboardFocus().ok()?.as_bool()
            || !element.CurrentIsEnabled().ok()?.as_bool()
            || element.CurrentIsPassword().ok()?.as_bool()
            || element.CurrentClassName().ok()?.to_string().contains("xterm")
        {
            return None;
        }
        let pattern = element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId).ok()?;
        let ranges = pattern.GetSelection().ok()?;
        if ranges.Length().ok()? != 1 {
            return None;
        }
        let range = ranges.GetElement(0).ok()?;
        let readonly = range.GetAttributeValue(UIA_IsReadOnlyAttributeId).ok()?;
        if readonly.Anonymous.Anonymous.vt != VT_BOOL || bool::try_from(&readonly).ok()? {
            return None;
        }
        let collapsed =
            range.CompareEndpoints(TextPatternRangeEndpoint_Start, &range, TextPatternRangeEndpoint_End).ok()? == 0;
        if !crate::selection_matches(expected, &range.GetText(-1).ok()?.to_string(), collapsed) {
            return None;
        }
        // 同一控件内不同位置可能有相同文字。只移动 UIA 的范围对象来量偏移，
        // 不移动系统光标，也不读取或保存选区外的正文。
        let document = pattern.DocumentRange().ok()?;
        const LIMIT: i32 = 1_000_000;
        let moved = range.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -LIMIT).ok()?;
        if !(-LIMIT..=0).contains(&moved)
            || range.CompareEndpoints(TextPatternRangeEndpoint_Start, &document, TextPatternRangeEndpoint_Start).ok()?
                != 0
        {
            return None;
        }
        let element = take_runtime_id(element.GetRuntimeId().ok()?)?;
        (GetForegroundWindow() == window).then_some(EditTarget {
            window: window as usize,
            pid,
            element,
            offset: moved.unsigned_abs() as usize,
        })
    }
}

fn take_runtime_id(array: *mut SAFEARRAY) -> Option<Vec<i32>> {
    if array.is_null() {
        return None;
    }
    unsafe {
        let result = (|| {
            let low = SafeArrayGetLBound(array, 1).ok()?;
            let high = SafeArrayGetUBound(array, 1).ok()?;
            let count = high.checked_sub(low)?.checked_add(1)?;
            if !(1..=128).contains(&count) || (*array).cbElements as usize != std::mem::size_of::<i32>() {
                return None;
            }
            let mut data = std::ptr::null_mut();
            SafeArrayAccessData(array, &mut data).ok()?;
            let ids = std::slice::from_raw_parts(data as *const i32, count as usize).to_vec();
            let _ = SafeArrayUnaccessData(array);
            Some(ids)
        })();
        let _ = SafeArrayDestroy(array);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Accessibility::{UIA_CustomControlTypeId, UIA_PaneControlTypeId, UIA_WindowControlTypeId};

    #[test]
    fn 自绘和空文本控件不允许复制() {
        for role in [None, Some(UIA_WindowControlTypeId), Some(UIA_PaneControlTypeId), Some(UIA_CustomControlTypeId)] {
            assert_eq!(control_hint(role), Hint::Unknown);
        }
        assert_eq!(control_hint(Some(UIA_ImageControlTypeId)), Hint::NonText);
        assert_eq!(control_hint(Some(UIA_DocumentControlTypeId)), Hint::Text);
        let unknown = Found::default().finish();
        assert_eq!(unknown.hint, Hint::Unknown);
        assert_eq!(unknown.reading, Reading::Unsupported { try_copy: false });
        let empty = Found { supported: true, text: true, ..Default::default() }.finish();
        assert_eq!(empty.copy, CopyRoute::None);
        assert_eq!(empty.reading, Reading::Empty { try_copy: false });
    }

    #[test]
    fn 复制需要明确证据且对象与终端有否决权() {
        for (edit, shortcut, expected) in [
            (Some(true), true, CopyRoute::StandardEdit),
            (Some(false), true, CopyRoute::None),
            (None, true, CopyRoute::Shortcut),
            (None, false, CopyRoute::None),
        ] {
            let found = || Found { edit, shortcut, supported: true, ..Default::default() };
            assert_eq!(found().finish().copy, expected);
            assert_eq!(Found { terminal: true, ..found() }.finish().copy, CopyRoute::None);
            assert_eq!(Found { object: true, ..found() }.finish().copy, CopyRoute::None);
        }
    }

    #[test]
    fn 权限拒绝禁止绕道重试() {
        for code in [E_ACCESSDENIED, RPC_E_ACCESS_DENIED] {
            let denied = optional::<()>(Err(code.into())).unwrap_err().probe();
            assert_eq!(denied.hint, Hint::Sensitive);
            assert_eq!(denied.copy, CopyRoute::None);
            assert_eq!(denied.reading, Reading::Protected);
        }
    }
}
