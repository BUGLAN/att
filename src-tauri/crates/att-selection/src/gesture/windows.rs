//! 只查询 USER32 元数据。不向前台进程发送命中测试消息，也不安装输入钩子。

use super::{Rect, Window};
use std::mem::size_of;
use std::sync::LazyLock;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetCursorInfo, GetForegroundWindow, GetGUIThreadInfo, GetWindowInfo, LoadCursorW,
    WindowFromPoint, CURSORINFO, CURSOR_SHOWING, GA_ROOT, GUITHREADINFO, GUI_INMENUMODE, GUI_INMOVESIZE, IDC_ARROW,
    IDC_IBEAM, WINDOWINFO,
};

/// 文本光标和普通箭头以外的光标（移动、调整大小、拖放、手形、十字等）不作猜测。
fn text_cursor() -> Option<bool> {
    static CURSORS: LazyLock<(usize, usize)> = LazyLock::new(|| unsafe {
        (LoadCursorW(std::ptr::null_mut(), IDC_IBEAM) as usize, LoadCursorW(std::ptr::null_mut(), IDC_ARROW) as usize)
    });
    let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    if unsafe { GetCursorInfo(&mut cursor) } == 0 || cursor.flags != CURSOR_SHOWING || cursor.hCursor.is_null() {
        return None;
    }
    let handle = cursor.hCursor as usize;
    (handle == CURSORS.0 || handle == CURSORS.1).then_some(handle == CURSORS.0)
}

/// OLE 拖放或缩放结束后光标通常已复原，在已有的按键轮询中检查按住期间的状态。
pub(crate) fn interrupted() -> bool {
    let mut gui = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    text_cursor().is_none()
        || (unsafe { GetGUIThreadInfo(0, &mut gui) } != 0 && gui.flags & (GUI_INMOVESIZE | GUI_INMENUMODE) != 0)
}

fn rect(r: RECT) -> Rect {
    Rect::new(r.left.into(), r.top.into(), (r.right - r.left).into(), (r.bottom - r.top).into())
}

fn info(hwnd: HWND) -> Option<WINDOWINFO> {
    let mut info = WINDOWINFO { cbSize: size_of::<WINDOWINFO>() as u32, ..Default::default() };
    (unsafe { GetWindowInfo(hwnd, &mut info) } != 0).then_some(info)
}

fn object_control(hwnd: HWND) -> bool {
    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
    let class = String::from_utf16_lossy(&buffer[..len as usize]);
    ["Button", "ScrollBar", "SysListView32", "SysTreeView32", "ToolbarWindow32", "msctls_trackbar32", "SysHeader32"]
        .iter()
        .any(|c| class.eq_ignore_ascii_case(c))
}

pub(super) fn window(point: (f64, f64)) -> Option<Window> {
    let hit = unsafe { WindowFromPoint(POINT { x: point.0 as i32, y: point.1 as i32 }) };
    let root = unsafe { GetAncestor(hit, GA_ROOT) };
    if root.is_null() || root != unsafe { GetForegroundWindow() } || object_control(hit) {
        return None;
    }
    let outer = info(root)?;
    let client = rect(outer.rcClient);
    let child = rect(info(hit)?.rcClient);
    // 系统标题栏、边框和标准滚动条都位于各自的客户区之外。
    if !client.contains(point.0, point.1) || !child.contains(point.0, point.1) {
        return None;
    }
    Some(Window { id: root as usize, frame: rect(outer.rcWindow), client, text_cursor: text_cursor()? })
}
