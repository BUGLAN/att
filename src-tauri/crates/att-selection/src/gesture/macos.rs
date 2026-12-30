//! 鼠标事件只查它命中的那个窗口；异步评估时再看终点的最前窗口。只读元数据。

use super::{Rect, Window};
use core_foundation::base::{CFType, TCFType};
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFStringRef;
use core_graphics::geometry::CGRect;
use core_graphics::window::{
    copy_window_info, kCGWindowBounds, kCGWindowLayer, kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionIncludingWindow, kCGWindowListOptionOnScreenOnly, kCGWindowNumber,
};
use std::cell::Cell;

thread_local! {
    static DOWN_WINDOW: Cell<Option<u32>> = const { Cell::new(None) };
}

pub(crate) fn set_window(id: i64) {
    DOWN_WINDOW.set(Some(u32::try_from(id).unwrap_or_default()));
}

fn value(info: &CFDictionary, key: CFStringRef) -> Option<CFType> {
    let raw = *info.find(key.cast())?;
    Some(unsafe { CFType::wrap_under_get_rule(raw) })
}

fn describe(info: CFDictionary) -> Option<Window> {
    let bounds = value(&info, unsafe { kCGWindowBounds })?.downcast::<CFDictionary>()?;
    let bounds = CGRect::from_dict_representation(&bounds)?;
    let number = |key| value(&info, key)?.downcast::<CFNumber>()?.to_i64();
    if number(unsafe { kCGWindowLayer })? != 0 {
        return None;
    }
    let id = usize::try_from(number(unsafe { kCGWindowNumber })?).ok()?;
    let frame = Rect::new(bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height);
    // 系统窗口信息不区分标题栏，给标题栏预留一行。
    let client = Rect::new(frame.x, frame.y + 24.0, frame.width, frame.height - 24.0);
    Some(Window { id, frame, client, text_cursor: false })
}

pub(super) fn window(point: (f64, f64)) -> Option<Window> {
    let (option, id) = match DOWN_WINDOW.take() {
        Some(0) => return None,
        Some(id) => (kCGWindowListOptionIncludingWindow, id),
        None => (kCGWindowListOptionOnScreenOnly, 0),
    };
    let windows = copy_window_info(option | kCGWindowListExcludeDesktopElements, id)?;
    windows
        .iter()
        .filter_map(|raw| {
            let info = unsafe { CFType::wrap_under_get_rule(*raw) }.downcast::<CFDictionary>()?;
            describe(info)
        })
        .find(|w| w.frame.contains(point.0, point.1))
}
