//! 前台窗口及子焦点快照。只对系统 Edit/RichEdit 询问密码状态和选区端点。

use super::{class_of, pid_of, Block, Check, TERMINAL_CLASSES};
use windows_sys::Win32::Foundation::{GetLastError, SetLastError, ERROR_ACCESS_DENIED, HWND, POINT};
use windows_sys::Win32::UI::Controls::{EM_GETPASSWORDCHAR, EM_GETSEL};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetWindowLongW, SendMessageTimeoutW, WindowFromPoint,
    ES_PASSWORD, GA_ROOT, GUITHREADINFO, GWL_STYLE, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) window: usize,
    pub(super) focus: usize,
    pub(super) pid: u32,
}

impl Target {
    pub(super) fn current() -> Check<Self> {
        unsafe {
            let window = GetForegroundWindow();
            let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
            if window.is_null() {
                return Err(Block::Unavailable);
            }
            if GetGUIThreadInfo(0, &mut info) == 0 {
                return Err(last_failure());
            }
            if info.hwndActive != window {
                return Err(Block::Unavailable);
            }
            let pid = pid_of(window);
            let target = Self { window: window as usize, focus: info.hwndFocus as usize, pid };
            (pid != 0 && (info.hwndFocus.is_null() || target.owns(info.hwndFocus)))
                .then_some(target)
                .ok_or(Block::Unavailable)
        }
    }

    pub(super) fn owns(self, hwnd: HWND) -> bool {
        unsafe { GetAncestor(hwnd, GA_ROOT) as usize == self.window && pid_of(hwnd) == self.pid }
    }

    pub(super) fn hit(self, x: i32, y: i32) -> bool {
        self.owns(unsafe { WindowFromPoint(POINT { x, y }) })
    }

    pub(super) fn terminal(self) -> bool {
        [self.window, self.focus]
            .into_iter()
            .any(|hwnd| hwnd != 0 && TERMINAL_CLASSES.contains(&class_of(hwnd as HWND).as_str()))
    }

    pub(super) fn edit(self) -> Check<Option<bool>> {
        let hwnd = self.focus as HWND;
        if hwnd.is_null() || !standard_class(&class_of(hwnd)) {
            return Ok(None);
        }
        if unsafe { GetWindowLongW(hwnd, GWL_STYLE) } & ES_PASSWORD != 0 || query(hwnd, EM_GETPASSWORDCHAR, 0, 0)? != 0
        {
            return Err(Block::Sensitive);
        }
        // EM_GETSEL 返回值只容纳两个 16 位偏移，改用系统封送的两个 DWORD。
        let (mut start, mut end) = (u32::MAX, u32::MAX);
        query(hwnd, EM_GETSEL, (&mut start as *mut u32) as usize, (&mut end as *mut u32) as isize)?;
        Ok(Some(start < end && end != u32::MAX))
    }
}

fn standard_class(name: &str) -> bool {
    ["Edit", "RichEdit", "RichEdit20A", "RichEdit20W", "RICHEDIT50W"].iter().any(|c| name.eq_ignore_ascii_case(c))
}

fn last_failure() -> Block {
    if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
        Block::Sensitive
    } else {
        Block::Unavailable
    }
}

fn query(hwnd: HWND, msg: u32, w: usize, l: isize) -> Check<usize> {
    unsafe {
        let mut result = 0;
        SetLastError(0);
        let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT;
        if SendMessageTimeoutW(hwnd, msg, w, l, flags, 70, &mut result) != 0 {
            Ok(result)
        } else {
            Err(last_failure())
        }
    }
}

/// 重新确认可接收 WM_COPY 的前台编辑框及非空选区，返回焦点 HWND 的地址。
pub fn standard_edit_focus() -> Option<usize> {
    let target = Target::current().ok()?;
    (!target.terminal() && target.edit().ok()? == Some(true) && Target::current() == Ok(target)).then_some(target.focus)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 标准消息只发给原生编辑框() {
        for name in ["EDIT", "RICHEDIT20W", "RichEdit50W"] {
            assert!(standard_class(name));
        }
        for name in ["Window Class", "RichEditCanvas", "Chrome_WidgetWin_1", "CustomEdit", ""] {
            assert!(!standard_class(name));
        }
    }

    #[test]
    fn 隐藏的原生编辑框区分插入点选区和密码() {
        use std::ptr::{null, null_mut};
        use windows_sys::core::w;
        use windows_sys::Win32::UI::Controls::{EM_SETPASSWORDCHAR, EM_SETSEL};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, SendMessageW};
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                w!("EDIT"),
                w!("甲乙丙"),
                0,
                0,
                0,
                200,
                40,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            );
            assert!(!hwnd.is_null());
            let target = Target { window: hwnd as usize, focus: hwnd as usize, pid: std::process::id() };
            SendMessageW(hwnd, EM_SETSEL, 1, 1);
            let caret = target.edit();
            SendMessageW(hwnd, EM_SETSEL, 1, 3);
            let selected = target.edit();
            SendMessageW(hwnd, EM_SETPASSWORDCHAR, '*' as usize, 0);
            let protected = target.edit();
            DestroyWindow(hwnd);
            assert_eq!(caret, Ok(Some(false)));
            assert_eq!(selected, Ok(Some(true)));
            assert_eq!(protected, Err(Block::Sensitive));
        }
    }
}
