//! 主动翻译要靠模拟复制时，临时保管用户剪贴板里的内容，读完选区再原样放回。
//!
//! 原则：拿不全就报错，不做「大概能恢复」；只有剪贴板仍是那次模拟复制写进去的内容时才放回，
//! 期间用户自己复制了别的东西就不动它。

/// 剪贴板内容的完整副本。
pub struct Snapshot(platform::Items);

impl Snapshot {
    /// 复制一份当前剪贴板。有内容读不出来时返回错误（调用方应放弃模拟复制）。
    pub fn capture() -> Result<Self, String> {
        platform::capture().map(Self)
    }

    /// 剪贴板的换代计数仍是 `expected` 时放回原内容，返回是否放回。
    /// `owner`：Windows 上作为剪贴板所有者的窗口句柄，macOS 不用。
    pub fn restore(self, expected: i64, owner: isize) -> Result<bool, String> {
        platform::restore(self.0, expected, owner)
    }
}

/// 剪贴板当前的换代计数：任何程序写一次就变。
pub fn change_count() -> Option<i64> {
    platform::change_count()
}

/// 剪贴板里的内容是不是「没有选中文字时复制了整行」：VS Code 系编辑器会这样做，并留下标记。
pub fn is_whole_line_copy() -> bool {
    platform::chromium_custom_data().is_some_and(|data| marks_empty_selection(&data))
}

/// 标记以 UTF-16LE 的 JSON 存在 Chromium 的自定义数据里。
fn marks_empty_selection(data: &[u8]) -> bool {
    let marker: Vec<u8> = r#""isFromEmptySelection":true"#.encode_utf16().flat_map(u16::to_le_bytes).collect();
    data.windows(marker.len()).any(|window| window == marker)
}

#[cfg(target_os = "macos")]
mod platform {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSData, NSString};

    /// 每个条目的全部类型与数据
    pub type Items = Vec<Vec<(Retained<NSString>, Retained<NSData>)>>;

    pub fn change_count() -> Option<i64> {
        Some(NSPasteboard::generalPasteboard().changeCount() as i64)
    }

    pub fn chromium_custom_data() -> Option<Vec<u8>> {
        let data = NSPasteboard::generalPasteboard().dataForType(&NSString::from_str("org.chromium.web-custom-data"));
        data.map(|data| data.to_vec())
    }

    pub fn capture() -> Result<Items, String> {
        let board = NSPasteboard::generalPasteboard();
        let before = board.changeCount();
        let mut items = Vec::new();
        for item in board.pasteboardItems().into_iter().flatten() {
            let mut entries = Vec::new();
            for kind in item.types() {
                match item.dataForType(&kind) {
                    Some(data) => entries.push((kind, data)),
                    None => return Err(format!("读不出剪贴板里的「{kind}」")),
                }
            }
            items.push(entries);
        }
        if board.changeCount() != before {
            return Err("剪贴板正在被其他程序修改".into());
        }
        Ok(items)
    }

    pub fn restore(items: Items, expected: i64, _owner: isize) -> Result<bool, String> {
        let mut writers: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = Vec::with_capacity(items.len());
        for entries in items {
            let item = NSPasteboardItem::new();
            for (kind, data) in entries {
                if !item.setData_forType(&data, &kind) {
                    return Err(format!("无法放回剪贴板里的「{kind}」"));
                }
            }
            writers.push(ProtocolObject::from_retained(item));
        }
        let board = NSPasteboard::generalPasteboard();
        if board.changeCount() as i64 != expected {
            return Ok(false);
        }
        board.clearContents();
        if !writers.is_empty() && !board.writeObjects(&NSArray::from_retained_slice(&writers)) {
            return Err("剪贴板拒绝写入".into());
        }
        Ok(true)
    }
}

#[cfg(windows)]
mod platform {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, HGLOBAL, HWND};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardFormatNameW,
        GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};

    /// (格式, 内容)
    pub type Items = Vec<(u32, Vec<u8>)>;

    const ATTEMPTS: usize = 8;
    const INTERVAL: Duration = Duration::from_millis(30);

    /// 句柄不是全局内存的格式：位图、调色板、图元文件、私有格式。
    /// CF_BITMAP 等由系统按同时存在的 DIB 自动合成，不用单独保管。
    fn is_handle_format(format: u32) -> bool {
        matches!(format, 2 | 3 | 9 | 14 | 0x80 | 0x82 | 0x83 | 0x8E | 0x200..=0x3FF)
    }

    /// OLE 的内部格式：只对原来的数据所有者有意义，放回去也用不了。
    const OLE_FORMATS: [&str; 9] = [
        "DataObject",
        "Ole Private Data",
        "ObjectLink",
        "OwnerLink",
        "Native",
        "Embed Source",
        "Link Source",
        "Link Source Descriptor",
        "Object Descriptor",
    ];

    struct Opened;

    impl Drop for Opened {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    /// 剪贴板同一时刻只允许一个程序打开，被占用时重试几次。
    fn open(owner: HWND) -> Result<Opened, String> {
        for attempt in 0..ATTEMPTS {
            if attempt > 0 {
                std::thread::sleep(INTERVAL);
            }
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Opened);
            }
        }
        Err("剪贴板正被其他程序占用".into())
    }

    fn format_name(format: u32) -> String {
        let mut buffer = [0u16; 128];
        let length = unsafe { GetClipboardFormatNameW(format, buffer.as_mut_ptr(), buffer.len() as i32) };
        String::from_utf16_lossy(&buffer[..length.max(0) as usize])
    }

    fn read(format: u32) -> Option<Vec<u8>> {
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return None;
            }
            let size = GlobalSize(handle as HGLOBAL);
            let source = GlobalLock(handle as HGLOBAL);
            if source.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(source as *const u8, size).to_vec();
            GlobalUnlock(handle as HGLOBAL);
            Some(bytes)
        }
    }

    pub fn change_count() -> Option<i64> {
        Some(i64::from(unsafe { GetClipboardSequenceNumber() }))
    }

    pub fn chromium_custom_data() -> Option<Vec<u8>> {
        let name: Vec<u16> = "Chromium Web Custom MIME Data Format\0".encode_utf16().collect();
        let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
        let _opened = open(std::ptr::null_mut()).ok()?;
        read(format)
    }

    pub fn capture() -> Result<Items, String> {
        let _opened = open(std::ptr::null_mut())?;
        let mut items = Vec::new();
        let mut unsupported = false;
        let mut format = 0;
        loop {
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                break;
            }
            if is_handle_format(format) {
                unsupported = true;
                continue;
            }
            let name = format_name(format);
            if OLE_FORMATS.contains(&name.as_str()) {
                continue;
            }
            match read(format) {
                Some(bytes) => items.push((format, bytes)),
                None => {
                    let label = if name.is_empty() { format!("格式 {format}") } else { name };
                    return Err(format!("读不出剪贴板里的「{label}」"));
                }
            }
        }
        if items.is_empty() && unsupported {
            return Err("剪贴板里只有无法保管的图形内容".into());
        }
        Ok(items)
    }

    /// 装好数据的全局内存；没交给剪贴板时随 `Drop` 释放。
    struct Block(HGLOBAL);

    impl Block {
        fn new(bytes: &[u8]) -> Result<Self, String> {
            unsafe {
                let block = Self(GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)));
                let target = if block.0.is_null() { std::ptr::null_mut() } else { GlobalLock(block.0) };
                if target.is_null() {
                    return Err("分配剪贴板内存失败".into());
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), target as *mut u8, bytes.len());
                GlobalUnlock(block.0);
                Ok(block)
            }
        }
    }

    impl Drop for Block {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { GlobalFree(self.0) };
            }
        }
    }

    pub fn restore(items: Items, expected: i64, owner: isize) -> Result<bool, String> {
        // 内存先全部备好：清空剪贴板之后不再有可失败的分配
        let blocks = items
            .iter()
            .map(|(format, bytes)| Ok((*format, Block::new(bytes)?)))
            .collect::<Result<Vec<_>, String>>()?;
        let _opened = open(owner as HWND)?;
        // 打开期间别的程序写不了：在这里比较计数，判断与放回之间不会插进新的复制
        if change_count() != Some(expected) {
            return Ok(false);
        }
        if unsafe { EmptyClipboard() } == 0 {
            return Err("清空剪贴板失败".into());
        }
        for (format, mut block) in blocks {
            if unsafe { SetClipboardData(format, block.0) }.is_null() {
                let code = unsafe { GetLastError() };
                return Err(format!("放回剪贴板格式 {format} 失败（错误码 {code}）"));
            }
            // 已归剪贴板所有
            block.0 = std::ptr::null_mut();
        }
        Ok(true)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub type Items = ();

    pub fn change_count() -> Option<i64> {
        None
    }

    pub fn chromium_custom_data() -> Option<Vec<u8>> {
        None
    }

    pub fn capture() -> Result<Items, String> {
        Err("当前平台不支持".into())
    }

    pub fn restore(_: Items, _: i64, _: isize) -> Result<bool, String> {
        Err("当前平台不支持".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 认出整行复制的标记() {
        let encode = |text: &str| text.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        assert!(marks_empty_selection(&encode(r#"{"version":1,"isFromEmptySelection":true,"mode":"rust"}"#)));
        assert!(!marks_empty_selection(&encode(r#"{"version":1,"isFromEmptySelection":false}"#)));
        assert!(!marks_empty_selection(b""));
    }
}
