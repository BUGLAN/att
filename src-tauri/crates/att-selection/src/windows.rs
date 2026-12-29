//! Windows：通过 UI Automation 读取前台应用的选区。
//!
//! 坐标是物理像素（进程按显示器感知 DPI），与窗口摆放用的坐标一致。
//! Chromium 系（Chrome / Edge / VS Code）有人查询时才打开网页的无障碍树，第一次可能读不到，要再试几次。

use crate::geometry::{Area, Rect};
use crate::{AppInfo, Reading};
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationTreeWalker, UIA_TextPatternId,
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
const WARM_UP_ATTEMPTS: usize = 4;
const WARM_UP_INTERVAL: Duration = Duration::from_millis(120);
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

static WARMED: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(Default::default);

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

pub fn read(at: Option<(f64, f64)>) -> Reading {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_null() {
        return Reading::Unsupported { try_copy: false };
    }
    let class = class_of(hwnd);
    let pid = pid_of(hwnd);
    let terminal = TERMINAL_CLASSES.contains(&class.as_str());
    let chromium = class.starts_with("Chrome_WidgetWin_");
    let automation = match automation() {
        Ok(automation) => automation,
        Err(error) => {
            tracing::warn!("UI Automation 不可用: {error}");
            return Reading::Unsupported { try_copy: !terminal };
        }
    };
    let first_time = WARMED.lock().unwrap_or_else(|e| e.into_inner()).insert(pid);
    let attempts = if first_time { WARM_UP_ATTEMPTS } else { 1 };
    let mut found = Found::default();
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(WARM_UP_INTERVAL);
        }
        found = read_once(&automation, at, pid);
        if found.protected {
            return Reading::Protected;
        }
        if let Some((text, area)) = found.selection.take() {
            return Reading::Selected { text, area, block: None };
        }
    }
    // 编辑器里内嵌的终端（xterm.js）同样不能模拟 Ctrl+C
    let copy_safe = !terminal && !found.in_terminal;
    if found.supported {
        // VS Code 的编辑区、网页里嵌的 PDF 会漏报选区
        Reading::Empty { try_copy: copy_safe && chromium }
    } else {
        Reading::Unsupported { try_copy: copy_safe }
    }
}

#[derive(Default)]
struct Found {
    selection: Option<(String, Option<Area>)>,
    supported: bool,
    protected: bool,
    in_terminal: bool,
}

fn automation() -> windows::core::Result<IUIAutomation> {
    unsafe {
        // 已初始化（S_FALSE / RPC_E_CHANGED_MODE）都不影响后续调用
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        if let Ok(tunable) = automation.cast::<IUIAutomation2>() {
            let _ = tunable.SetConnectionTimeout(UIA_TIMEOUT_MS);
            let _ = tunable.SetTransactionTimeout(UIA_TIMEOUT_MS);
        }
        Ok(automation)
    }
}

fn read_once(automation: &IUIAutomation, at: Option<(f64, f64)>, pid: u32) -> Found {
    let mut found = Found::default();
    let Ok(walker) = (unsafe { automation.RawViewWalker() }) else { return found };
    if let Ok(focused) = unsafe { automation.GetFocusedElement() } {
        found.in_terminal = unsafe { focused.CurrentClassName() }.is_ok_and(|name| name.to_string().contains("xterm"));
        search(&walker, focused, &mut found);
    }
    if found.selection.is_none() && !found.protected {
        let hit = at.and_then(|(x, y)| unsafe { automation.ElementFromPoint(POINT { x: x as i32, y: y as i32 }) }.ok());
        // 光标下可能是别的应用的窗口
        if let Some(hit) = hit.filter(|hit| unsafe { hit.CurrentProcessId() }.is_ok_and(|owner| owner as u32 == pid)) {
            search(&walker, hit, &mut found);
        }
    }
    found
}

/// 从元素开始往上找第一个有选区的文本容器。
fn search(walker: &IUIAutomationTreeWalker, start: IUIAutomationElement, found: &mut Found) {
    let mut current = Some(start);
    for _ in 0..ANCESTORS {
        let Some(element) = current else { return };
        if unsafe { element.CurrentIsPassword() }.is_ok_and(|password| password.as_bool()) {
            found.protected = true;
            return;
        }
        let pattern = unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) };
        if let Ok(pattern) = pattern {
            found.supported = true;
            if let Some(selection) = selection_of(&pattern) {
                found.selection = Some(selection);
                return;
            }
        }
        current = unsafe { walker.GetParentElement(&element) }.ok();
    }
}

fn selection_of(pattern: &IUIAutomationTextPattern) -> Option<(String, Option<Area>)> {
    let ranges = unsafe { pattern.GetSelection() }.ok()?;
    let count = unsafe { ranges.Length() }.ok()?;
    let mut texts = Vec::new();
    let mut lines = Vec::new();
    for index in 0..count {
        let Ok(range) = (unsafe { ranges.GetElement(index) }) else { continue };
        if let Ok(text) = unsafe { range.GetText(-1) } {
            texts.push(text.to_string());
        }
        if let Ok(array) = unsafe { range.GetBoundingRectangles() } {
            lines.extend(take_rects(array));
        }
    }
    let text = texts.join("\n");
    if text.trim().is_empty() {
        return None;
    }
    let area = lines
        .last()
        .copied()
        .map(|end| Area { bounds: lines.iter().skip(1).fold(lines[0], |all, line| all.union(line)), end });
    Some((text, area))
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
            if high >= low && SafeArrayAccessData(array, &mut data).is_ok() {
                let values = std::slice::from_raw_parts(data as *const f64, (high - low + 1) as usize);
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
