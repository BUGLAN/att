//! 主动翻译要靠模拟复制时，临时保管用户剪贴板里的内容，读完选区再原样放回。
//!
//! 原则：拿不全就报错，不做「大概能恢复」；只有剪贴板仍是那次模拟复制写进去的内容时才放回，
//! 期间用户自己复制了别的东西就不动它。

/// 剪贴板内容的完整副本。
pub struct Snapshot(platform::Items);

impl Snapshot {
    /// 复制一份当前剪贴板。有内容读不出来时返回错误（调用方应放弃模拟复制）。
    pub fn capture() -> Result<Self, String> {
        platform::capture(false).map(|(items, _)| Self(items))
    }

    /// 主动取词只接受可完整还原的格式。在保管数据的同一把系统锁内记录序号，
    /// 包括读取延迟渲染的格式所引起的变化。
    pub fn capture_for_copy() -> Result<(Self, i64), String> {
        platform::capture(true).map(|(items, count)| (Self(items), count))
    }

    /// 剪贴板的换代计数仍是 `expected` 时放回原内容，返回是否放回。
    /// `owner`：Windows 上作为剪贴板所有者的窗口句柄，macOS 不用。
    pub fn restore(self, expected: i64, owner: isize) -> Result<bool, String> {
        self.restore_count(expected, owner).map(|count| count.is_some())
    }

    /// 返回放回后的序号。监控只能跳过这个序号，不能重新查询而误跳过用户下一次复制。
    pub fn restore_count(self, expected: i64, owner: isize) -> Result<Option<i64>, String> {
        platform::restore(self.0, expected, owner)
    }
}

/// 此次复制的读取结果。文本格式损坏也要用原序号归还剪贴板。
pub struct Copied {
    pub count: i64,
    pub text: Result<Option<String>, String>,
}

/// 复制可能先清空、再稍后交付格式。只在写入方已完成且出现内容时提前结束等待。
#[cfg(any(windows, target_os = "macos"))]
pub fn copy_ready() -> bool {
    platform::copy_ready()
}

/// 仅在剪贴板仍属同一代时读取，Windows 另外要求所有者属于目标进程。
#[cfg(any(windows, target_os = "macos"))]
pub fn read_copy(expected: i64, pid: u32) -> Result<Copied, String> {
    platform::read_copy(expected, pid)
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

    pub fn copy_ready() -> bool {
        NSPasteboard::generalPasteboard().types().is_some_and(|types| types.count() > 0)
    }

    pub fn read_copy(expected: i64, _pid: u32) -> Result<super::Copied, String> {
        let board = NSPasteboard::generalPasteboard();
        let unchanged = || board.changeCount() as i64 == expected;
        if !unchanged() {
            return Err("剪贴板已更新，未读取".into());
        }
        let text = board
            .stringForType(&NSString::from_str("public.utf8-plain-text"))
            .filter(|_| !super::is_whole_line_copy())
            .map(|text| text.to_string());
        if !unchanged() {
            return Err("读取期间剪贴板已更新，保留新内容".into());
        }
        Ok(super::Copied { count: expected, text: Ok(text) })
    }

    pub fn capture(_strict: bool) -> Result<(Items, i64), String> {
        let board = NSPasteboard::generalPasteboard();
        let before = board.changeCount();
        let mut items = Vec::new();
        let original = board.pasteboardItems().ok_or("无法枚举剪贴板条目")?;
        for item in original {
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
        Ok((items, before as i64))
    }

    pub fn restore(items: Items, expected: i64, _owner: isize) -> Result<Option<i64>, String> {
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
            return Ok(None);
        }
        // AppKit 没有跨进程锁。准备好所有数据再交接所有权，若又换代就停止写入。
        let cleared = board.clearContents();
        if board.changeCount() != cleared {
            return Ok(None);
        }
        if !writers.is_empty() && !board.writeObjects(&NSArray::from_retained_slice(&writers)) {
            return Err("剪贴板拒绝写入".into());
        }
        Ok(Some(board.changeCount() as i64))
    }
}

#[cfg(windows)]
mod platform {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{GetLastError, GlobalFree, SetLastError, HGLOBAL, HWND};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
        GetClipboardFormatNameW, GetClipboardOwner, GetClipboardSequenceNumber, GetOpenClipboardWindow,
        IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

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
        let number = unsafe { GetClipboardSequenceNumber() };
        (number != 0).then_some(i64::from(number))
    }

    pub fn chromium_custom_data() -> Option<Vec<u8>> {
        let _opened = open(std::ptr::null_mut()).ok()?;
        custom_data_locked()
    }

    fn custom_data_locked() -> Option<Vec<u8>> {
        let name: Vec<u16> = "Chromium Web Custom MIME Data Format\0".encode_utf16().collect();
        let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
        read(format)
    }

    pub fn copy_ready() -> bool {
        unsafe { GetOpenClipboardWindow().is_null() && CountClipboardFormats() > 0 }
    }

    fn text_locked() -> Result<Option<String>, String> {
        const CF_UNICODETEXT: u32 = 13;
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0
            || custom_data_locked().is_some_and(|data| super::marks_empty_selection(&data))
        {
            return Ok(None);
        }
        let bytes = read(CF_UNICODETEXT).ok_or("无法读取剪贴板文本")?;
        decode_text(&bytes).map(Some)
    }

    fn decode_text(bytes: &[u8]) -> Result<String, String> {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .take_while(|unit| *unit != 0)
            .collect();
        String::from_utf16(&units).map_err(|_| "剪贴板文本编码无效".into())
    }

    fn owns_copy(writer: u32, pid: u32, current: Option<i64>, expected: i64) -> bool {
        writer != 0 && writer == pid && current == Some(expected)
    }

    pub fn read_copy(expected: i64, pid: u32) -> Result<super::Copied, String> {
        let _opened = open(std::ptr::null_mut())?;
        let mut writer = 0;
        let hwnd = unsafe { GetClipboardOwner() };
        if !hwnd.is_null() {
            unsafe { GetWindowThreadProcessId(hwnd, &mut writer) };
        }
        if !owns_copy(writer, pid, change_count(), expected) {
            return Err("无法确认剪贴板来自目标应用，保留新内容".into());
        }
        let text = text_locked();
        // GetClipboardData 可让原所有者延迟渲染文本，引起换代。在持锁期间取得最终序号。
        let count = change_count().ok_or("无法核对剪贴板序号")?;
        Ok(super::Copied { count, text })
    }

    pub fn capture(strict: bool) -> Result<(Items, i64), String> {
        let _opened = open(std::ptr::null_mut())?;
        let mut items = Vec::new();
        let mut unsupported = false;
        let mut bitmap = false;
        let mut format = 0;
        loop {
            unsafe { SetLastError(0) };
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                if unsafe { GetLastError() } != 0 {
                    return Err("无法枚举剪贴板格式".into());
                }
                break;
            }
            if is_handle_format(format) {
                if strict && format != 2 {
                    return Err("剪贴板含无法保管的句柄格式".into());
                }
                bitmap |= format == 2;
                unsupported = true;
                continue;
            }
            let name = format_name(format);
            if OLE_FORMATS.contains(&name.as_str()) {
                // OLE 的进程内传输信息不能作为全局内存重新发布。遇到真正的链接或嵌入对象直接放弃。
                if strict && !matches!(name.as_str(), "DataObject" | "Ole Private Data") {
                    return Err("剪贴板含无法还原的链接或嵌入对象".into());
                }
                unsupported = true;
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
        if strict && bitmap && !items.iter().any(|(format, _)| matches!(format, 8 | 17)) {
            return Err("剪贴板位图缺少可还原的图像数据".into());
        }
        if items.is_empty() && unsupported {
            return Err("剪贴板里只有无法保管的格式".into());
        }
        Ok((items, change_count().ok_or("无法核对剪贴板序号")?))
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

    pub fn restore(items: Items, expected: i64, owner: isize) -> Result<Option<i64>, String> {
        // 内存先全部备好：清空剪贴板之后不再有可失败的分配
        let blocks = items
            .iter()
            .map(|(format, bytes)| Ok((*format, Block::new(bytes)?)))
            .collect::<Result<Vec<_>, String>>()?;
        let _opened = open(owner as HWND)?;
        // 打开期间别的程序写不了：在这里比较计数，判断与放回之间不会插进新的复制
        if change_count() != Some(expected) {
            return Ok(None);
        }
        if unsafe { EmptyClipboard() } == 0 {
            return Err("清空剪贴板失败".into());
        }
        let mut failure = None;
        for (format, mut block) in blocks {
            if unsafe { SetClipboardData(format, block.0) }.is_null() {
                let code = unsafe { GetLastError() };
                failure.get_or_insert_with(|| format!("放回剪贴板格式 {format} 失败（错误码 {code}）"));
                continue;
            }
            // 已归剪贴板所有
            block.0 = std::ptr::null_mut();
        }
        if let Some(error) = failure {
            return Err(error);
        }
        change_count().map(Some).ok_or_else(|| "无法核对已恢复剪贴板序号".into())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn 未知进程或换过一代不认领() {
            assert!(owns_copy(42, 42, Some(7), 7));
            assert!(!owns_copy(0, 0, Some(7), 7));
            assert!(!owns_copy(43, 42, Some(7), 7));
            assert!(!owns_copy(42, 42, Some(8), 7));
            assert!(!owns_copy(42, 42, None, 7));
        }

        #[test]
        fn 只读终止符前的合法文本() {
            let data: Vec<_> = "🍃 选区\r\n\0后续内存".encode_utf16().flat_map(u16::to_le_bytes).collect();
            assert_eq!(decode_text(&data).unwrap(), "🍃 选区\r\n");
            assert!(decode_text(&[0x00, 0xd8, 0, 0]).is_err());
        }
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

    pub fn capture(_: bool) -> Result<(Items, i64), String> {
        Err("当前平台不支持".into())
    }

    pub fn restore(_: Items, _: i64, _: isize) -> Result<Option<i64>, String> {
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
