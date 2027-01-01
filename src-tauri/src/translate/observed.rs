//! 只关联这次操作之后的系统复制。监听和匹配只看元数据，用户确认后才读取文字。
//! Windows 以系统通知为准；macOS 的 changeCount 不提供写入方，只允许在真实复制按键后关联。

use crate::{clipboard, desktop};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    sequence: i64,
    epoch: u64,
    pid: u32,
    // macOS 的前台目标是应用，Windows 还限定具体窗口。
    #[cfg(windows)]
    window: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mark {
    at: Instant,
    stamp: Option<Stamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket {
    stamp: Stamp,
    // 缺少所有者只可由物理复制按键放行。明确属于其他进程的通知在采样时即丢弃。
    owner: Option<usize>,
}

pub(super) fn start() -> Result<(), String> {
    platform::start()
}

/// 鼠标按下或物理复制按键触发时取基线，不打开剪贴板。
pub(super) fn mark() -> Mark {
    Mark { at: Instant::now(), stamp: platform::stamp() }
}

/// 手势的有效期由调用方控制。必须是当前前台窗口所属进程写入的文本。
pub(super) fn changed(mark: Mark, pid: u32) -> Option<Ticket> {
    associate(mark, pid, false)
}

/// 仅供真实复制按键回调取得的基线使用；未知来源只在此短窗口内有效。
pub(super) fn manual(mark: Mark, pid: u32) -> Option<Ticket> {
    if mark.at.elapsed() > Duration::from_millis(1500) {
        return None;
    }
    associate(mark, pid, true)
}

fn associate(mark: Mark, pid: u32, manual: bool) -> Option<Ticket> {
    let before = mark.stamp?;
    let now = platform::stamp()?;
    if !before.accepts(now, pid) {
        return None;
    }
    let ticket = platform::latest(now)?;
    (ticket.matches(now, manual) && valid(ticket)).then_some(ticket)
}

impl Ticket {
    fn matches(self, now: Stamp, manual: bool) -> bool {
        self.stamp == now && (manual || self.owner.is_some())
    }
}

impl Stamp {
    fn accepts(self, now: Self, pid: u32) -> bool {
        self.pid == pid && self.sequence != now.sequence && Self { sequence: now.sequence, ..self } == now
    }
}

pub(super) fn valid(ticket: Ticket) -> bool {
    platform::current() == Some(ticket)
}

/// 读正文复用桌面的互斥锁。等锁、自定义格式检查及读取期间任何换代都作废。
pub(super) fn read(ticket: Ticket) -> Result<String, String> {
    read_checked(|| valid(ticket), att_selection::snapshot::is_whole_line_copy, desktop::current_clipboard_text)
}

fn read_checked(
    valid: impl Fn() -> bool,
    whole_line: impl FnOnce() -> bool,
    text: impl FnOnce() -> String,
) -> Result<String, String> {
    const CHANGED: &str = "原窗口或剪贴板已变化，请重新选中文字";
    if !valid() {
        return Err(CHANGED.into());
    }
    if whole_line() {
        return Err("请先选中文字".into());
    }
    if !valid() {
        return Err(CHANGED.into());
    }
    let text = text();
    if !valid() {
        return Err(CHANGED.into());
    }
    if text.trim().is_empty() {
        return Err("未读到复制的文字，请重新复制".into());
    }
    Ok(text)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ptr::{null, null_mut};
    use std::sync::{mpsc, Mutex, OnceLock};
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::DataExchange::{
        AddClipboardFormatListener, GetClipboardOwner, IsClipboardFormatAvailable, RemoveClipboardFormatListener,
    };
    use windows_sys::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetAncestor, GetForegroundWindow, GetMessageW,
        GetWindowThreadProcessId, IsWindowVisible, GA_ROOT, HWND_MESSAGE, MSG, WM_CLIPBOARDUPDATE,
    };

    static LAST: Mutex<Option<Ticket>> = Mutex::new(None);

    pub(super) fn start() -> Result<(), String> {
        static STARTED: OnceLock<Result<(), String>> = OnceLock::new();
        STARTED
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel();
                std::thread::Builder::new()
                    .name("att-copy-notifications".into())
                    .spawn(move || listen(tx))
                    .map_err(|e| format!("无法启动复制监听线程：{e}"))?;
                rx.recv().map_err(|_| "复制监听线程提前退出".to_string())?
            })
            .clone()
    }

    fn listen(ready: mpsc::Sender<Result<(), String>>) {
        // 使用系统窗口类和纯消息窗口；剪贴板变更通过 PostMessage 投递给该线程。
        unsafe {
            let window = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            );
            if window.is_null() {
                let _ = ready.send(Err(format!("无法创建复制监听窗口：{}", std::io::Error::last_os_error())));
                return;
            }
            if AddClipboardFormatListener(window) == 0 {
                let _ = ready.send(Err(format!("无法注册复制通知：{}", std::io::Error::last_os_error())));
                DestroyWindow(window);
                return;
            }
            let _ = ready.send(Ok(()));
            let mut message = MSG::default();
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                if message.hwnd == window && message.message == WM_CLIPBOARDUPDATE {
                    let event = current();
                    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = event;
                } else {
                    DispatchMessageW(&message);
                }
            }
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
            RemoveClipboardFormatListener(window);
            DestroyWindow(window);
        }
    }

    fn pid(window: HWND) -> Option<u32> {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(window, &mut pid) };
        (pid != 0 && pid != std::process::id()).then_some(pid)
    }

    pub(super) fn stamp() -> Option<Stamp> {
        let epoch = clipboard::external_epoch()?;
        let window = unsafe { GetForegroundWindow() };
        let pid = pid(window)?;
        // Windows 无剪贴板访问权限时返回 0，不能把随后恢复访问误认作新复制。
        let sequence = desktop::clipboard_change_count().filter(|n| *n != 0)?;
        Some(Stamp { sequence, epoch, pid, window: window as usize })
    }

    pub(super) fn latest(_: Stamp) -> Option<Ticket> {
        *LAST.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn current() -> Option<Ticket> {
        let before = stamp()?;
        let owner = unsafe { GetClipboardOwner() };
        if !owner.is_null() {
            if pid(owner)? != before.pid {
                return None;
            }
            // 允许同进程的隐藏剪贴板辅助窗口，拒绝同进程另一个可见窗口。
            let root = unsafe { GetAncestor(owner, GA_ROOT) };
            if root as usize != before.window && unsafe { IsWindowVisible(root) } != 0 {
                return None;
            }
        }
        if unsafe {
            IsClipboardFormatAvailable(CF_UNICODETEXT.into()) == 0 || IsClipboardFormatAvailable(CF_HDROP.into()) != 0
        } || stamp()? != before
        {
            return None;
        }
        Some(Ticket { stamp: before, owner: (!owner.is_null()).then_some(owner as usize) })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString, NSWorkspace};

    pub(super) fn start() -> Result<(), String> {
        // 在调用方的短窗口内按需比较 changeCount，无需常驻轮询。
        autoreleasepool(|_| desktop::clipboard_change_count())
            .map(|_| ())
            .ok_or_else(|| "无法获取剪贴板换代计数".into())
    }

    pub(super) fn stamp() -> Option<Stamp> {
        autoreleasepool(|_| {
            // 键盘在翻译悬浮窗里：这时的复制是悬浮窗自己的，不能算到前台应用头上
            if super::super::panel::has_focus() {
                return None;
            }
            let epoch = clipboard::external_epoch()?;
            let pid = u32::try_from(NSWorkspace::sharedWorkspace().frontmostApplication()?.processIdentifier()).ok()?;
            let sequence = desktop::clipboard_change_count()?;
            (pid > 0 && pid != std::process::id()).then_some(Stamp { sequence, epoch, pid })
        })
    }

    pub(super) fn latest(now: Stamp) -> Option<Ticket> {
        Some(Ticket { stamp: now, owner: None })
    }

    pub(super) fn current() -> Option<Ticket> {
        autoreleasepool(|_| {
            let before = stamp()?;
            let types = NSPasteboard::generalPasteboard().types()?;
            if !types.containsObject(unsafe { NSPasteboardTypeString })
                || types.containsObject(unsafe { NSPasteboardTypeFileURL })
                || stamp()? != before
            {
                return None;
            }
            latest(before)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const BEFORE: Stamp = Stamp {
        sequence: 77,
        pid: 23,
        epoch: 4,
        #[cfg(windows)]
        window: 110,
    };
    const AFTER: Stamp = Stamp { sequence: 83, ..BEFORE };

    #[test]
    fn 只接受原窗口的新换代且不得跨过内部操作() {
        assert!(BEFORE.accepts(AFTER, 23));
        assert!(!BEFORE.accepts(BEFORE, 23));
        assert!(!BEFORE.accepts(AFTER, 45));
        assert!(!BEFORE.accepts(Stamp { pid: 24, ..AFTER }, 23));
        assert!(!BEFORE.accepts(Stamp { epoch: 5, ..AFTER }, 23));
        #[cfg(windows)]
        assert!(!BEFORE.accepts(Stamp { window: 111, ..AFTER }, 23));
    }

    #[test]
    fn 未知来源须真实按键且迟到的通知不能套用新换代() {
        let unknown = Ticket { stamp: AFTER, owner: None };
        assert!(!unknown.matches(AFTER, false));
        assert!(unknown.matches(AFTER, true));
        let known = Ticket { owner: Some(44), ..unknown };
        assert!(known.matches(AFTER, false));
        assert!(!known.matches(Stamp { sequence: 88, ..AFTER }, true));
    }

    #[test]
    fn 点击前已失效或检测到整行标记时不读正文() {
        assert!(read_checked(|| false, || panic!(), || panic!()).is_err());
        assert!(read_checked(|| true, || true, || panic!()).is_err());
    }

    #[test]
    fn 读取期间换代或空白内容不能提交() {
        let valid = Cell::new(true);
        assert!(read_checked(
            || valid.get(),
            || {
                valid.set(false);
                false
            },
            || panic!()
        )
        .is_err());
        valid.set(true);
        assert!(read_checked(
            || valid.get(),
            || false,
            || {
                valid.set(false);
                "已被替换".into()
            }
        )
        .is_err());
        assert!(read_checked(|| true, || false, || " \t".into()).is_err());
        assert_eq!(read_checked(|| true, || false, || " 正文 ".into()).unwrap(), " 正文 ");
    }
}
