//! macOS：通过辅助功能接口（AXUIElement）读取前台应用的选区。
//!
//! 各类应用的实际行为（2026-12 实测）：
//! - Chrome / Electron 平时不建网页的无障碍树，读一次应用的 `AXRole`（Electron 还要设 `AXManualAccessibility`）
//!   才会按需打开，第一次读可能还没准备好；能给文字，选区坐标是零尺寸；跨段的选区不带换行，要按段落再取一遍；
//! - Safari 的网页没有 `AXSelectedText`，要走 text marker 那一套；坐标可用；
//! - 预览里的 PDF 只给文字，不给坐标；原生文本框文字和坐标都有。

use crate::geometry::{Area, Rect};
use crate::{AppInfo, Reading};
use core_foundation::array::CFArray;
use core_foundation::base::{CFRange, CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::{NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace};
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementIsAttributeSettable(element: CFTypeRef, attribute: CFStringRef, settable: *mut bool) -> i32;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementCopyAttributeValue(element: CFTypeRef, attribute: CFStringRef, value: *mut CFTypeRef) -> i32;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        parameter: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetAttributeValue(element: CFTypeRef, attribute: CFStringRef, value: CFTypeRef) -> i32;
    fn AXUIElementCopyElementAtPosition(application: CFTypeRef, x: f32, y: f32, element: *mut CFTypeRef) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, seconds: f32) -> i32;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueCreate(kind: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(value: CFTypeRef, kind: u32, out: *mut c_void) -> bool;
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn IsSecureEventInputEnabled() -> bool;
}

const AX_VALUE_CG_RECT: u32 = 3;
const AX_VALUE_CF_RANGE: u32 = 4;
/// kAXErrorNoValue：有这个属性，只是现在没有值
const AX_ERROR_NO_VALUE: i32 = -25212;

/// 应用无响应时单次询问最多等这么久。
const MESSAGING_TIMEOUT: f32 = 0.4;
/// 第一次读某个应用时，等它把无障碍树建起来。
const WARM_UP_ATTEMPTS: usize = 4;
const WARM_UP_INTERVAL: Duration = Duration::from_millis(120);
/// 按段落取选区最多花这么久；超时就用不分段的原文。
const PARAGRAPH_BUDGET: Duration = Duration::from_millis(250);
/// 从光标下的元素往上找几层。
const ANCESTORS: usize = 6;

/// 已经打开过无障碍树的应用（进程号）。
static WARMED: LazyLock<Mutex<HashSet<i32>>> = LazyLock::new(Default::default);

#[repr(C)]
#[derive(Default)]
struct RawRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

struct Element(CFType);

impl Element {
    fn application(pid: i32) -> Option<Self> {
        let raw = unsafe { AXUIElementCreateApplication(pid) };
        if raw.is_null() {
            return None;
        }
        let element = Self(unsafe { CFType::wrap_under_create_rule(raw) });
        unsafe { AXUIElementSetMessagingTimeout(element.raw(), MESSAGING_TIMEOUT) };
        Some(element)
    }

    fn from_value(value: CFType) -> Option<Self> {
        (value.type_of() == unsafe { AXUIElementGetTypeID() }).then_some(Self(value))
    }

    fn raw(&self) -> CFTypeRef {
        self.0.as_CFTypeRef()
    }

    fn attribute(&self, name: &str) -> Result<CFType, i32> {
        let name = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        let status = unsafe { AXUIElementCopyAttributeValue(self.raw(), name.as_concrete_TypeRef(), &mut value) };
        wrap(status, value)
    }

    fn query(&self, name: &str, parameter: &CFType) -> Result<CFType, i32> {
        let name = CFString::new(name);
        let mut value: CFTypeRef = std::ptr::null();
        let status = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                self.raw(),
                name.as_concrete_TypeRef(),
                parameter.as_CFTypeRef(),
                &mut value,
            )
        };
        wrap(status, value)
    }

    fn string(&self, name: &str) -> Result<String, i32> {
        self.attribute(name).map(|value| value.downcast::<CFString>().map(|s| s.to_string()).unwrap_or_default())
    }

    fn rect(&self, name: &str) -> Option<Rect> {
        self.attribute(name).ok().and_then(|value| rect_of(&value))
    }

    fn element(&self, name: &str) -> Option<Element> {
        self.attribute(name).ok().and_then(Element::from_value)
    }

    fn at(&self, point: (f64, f64)) -> Option<Element> {
        let mut found: CFTypeRef = std::ptr::null();
        let status =
            unsafe { AXUIElementCopyElementAtPosition(self.raw(), point.0 as f32, point.1 as f32, &mut found) };
        wrap(status, found).ok().and_then(Element::from_value)
    }

    fn is_password(&self) -> bool {
        self.string("AXSubrole").is_ok_and(|subrole| subrole == "AXSecureTextField")
    }
}

fn wrap(status: i32, value: CFTypeRef) -> Result<CFType, i32> {
    if status != 0 {
        return Err(status);
    }
    if value.is_null() {
        return Err(AX_ERROR_NO_VALUE);
    }
    Ok(unsafe { CFType::wrap_under_create_rule(value) })
}

/// 取出 AXValue 里的结构体；类型不符时返回 None。
fn ax_value<T: Default>(value: &CFType, kind: u32) -> Option<T> {
    if value.type_of() != unsafe { AXValueGetTypeID() } {
        return None;
    }
    let mut out = T::default();
    unsafe { AXValueGetValue(value.as_CFTypeRef(), kind, (&mut out as *mut T).cast()) }.then_some(out)
}

fn rect_of(value: &CFType) -> Option<Rect> {
    let raw: RawRect = ax_value(value, AX_VALUE_CG_RECT)?;
    Some(Rect::new(raw.x, raw.y, raw.width, raw.height)).filter(Rect::is_usable)
}

#[repr(C)]
#[derive(Default)]
struct RawRange {
    location: isize,
    length: isize,
}

fn range_value(location: isize, length: isize) -> Option<CFType> {
    let range = CFRange { location, length };
    let raw = unsafe { AXValueCreate(AX_VALUE_CF_RANGE, (&range as *const CFRange).cast()) };
    (!raw.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(raw) })
}

/// 一个元素上的选区；`Ok(None)` = 支持但没有选中，`Err(())` = 不支持。
fn selection_of(element: &Element) -> Result<Option<(String, Option<Area>)>, ()> {
    let plain = element.string("AXSelectedText");
    if let Ok(text) = &plain {
        if !text.trim().is_empty() {
            let area = range_area(element, text);
            return Ok(Some((with_paragraphs(element, text).unwrap_or_else(|| text.clone()), area)));
        }
    }
    // WebKit / Chromium 的网页：选区用不透明的 text marker 表示
    let marker = element.attribute("AXSelectedTextMarkerRange");
    if let Ok(marker) = &marker {
        let text = element
            .query("AXStringForTextMarkerRange", marker)
            .ok()
            .and_then(|value| value.downcast::<CFString>())
            .map(|text| text.to_string())
            .unwrap_or_default();
        if !text.trim().is_empty() {
            let bounds = element.query("AXBoundsForTextMarkerRange", marker).ok().and_then(|value| rect_of(&value));
            return Ok(Some((text, bounds.map(|bounds| Area { bounds, end: last_line(&bounds) }))));
        }
    }
    let supported = |result: Result<(), i32>| !matches!(result, Err(status) if status != AX_ERROR_NO_VALUE);
    if supported(plain.map(|_| ())) || supported(marker.map(|_| ())) {
        Ok(None)
    } else {
        Err(())
    }
}

/// Chromium 把跨段的选区首尾相接成一行：按段落逐段取一遍，用换行连起来。
/// 逐段拼接必须与原文完全一致才采用，否则返回 None。
fn with_paragraphs(element: &Element, text: &str) -> Option<String> {
    if text.contains('\n') {
        return None;
    }
    let range = element.attribute("AXSelectedTextRange").ok()?;
    let RawRange { location, .. } = ax_value(&range, AX_VALUE_CF_RANGE)?;
    let mut from = element.query("AXTextMarkerForIndex", &CFNumber::from(location as i64).as_CFType()).ok()?;
    let started = Instant::now();
    let mut paragraphs = Vec::new();
    let mut rest = text;
    while !rest.is_empty() && started.elapsed() < PARAGRAPH_BUDGET {
        let to = element.query("AXNextParagraphEndTextMarkerForTextMarker", &from).ok()?;
        let ends = CFArray::from_CFTypes(&[from, to.clone()]);
        let range = element.query("AXTextMarkerRangeForUnorderedTextMarkers", &ends.as_CFType()).ok()?;
        let paragraph = element.query("AXStringForTextMarkerRange", &range).ok()?.downcast::<CFString>()?.to_string();
        let (paragraph, remaining) = take_paragraph(rest, &paragraph)?;
        paragraphs.push(paragraph);
        rest = remaining;
        from = to;
    }
    (rest.is_empty() && paragraphs.len() > 1).then(|| paragraphs.join("\n"))
}

/// 从剩余原文开头取走一段；最后一段可能只选了前半截。内容对不上返回 None。
fn take_paragraph<'a>(rest: &'a str, paragraph: &str) -> Option<(&'a str, &'a str)> {
    if paragraph.is_empty() {
        return None;
    }
    match rest.strip_prefix(paragraph) {
        Some(remaining) => Some((&rest[..paragraph.len()], remaining)),
        None if paragraph.starts_with(rest) => Some((rest, "")),
        None => None,
    }
}

/// 只知道外框时，把末尾估计在右下角那一行。
fn last_line(bounds: &Rect) -> Rect {
    let height = bounds.height.min(24.0);
    Rect::new(bounds.x, bounds.bottom() - height, bounds.width, height)
}

/// 用字符范围问选区坐标：整个选区的外框，加上最后一个可见字符那一行。
fn range_area(element: &Element, text: &str) -> Option<Area> {
    let range = element.attribute("AXSelectedTextRange").ok()?;
    let RawRange { location, length } = ax_value(&range, AX_VALUE_CF_RANGE)?;
    let bounds = element.query("AXBoundsForRange", &range).ok().and_then(|value| rect_of(&value))?;
    let visible = text.trim_end().encode_utf16().count() as isize;
    let end = (visible > 0 && visible <= length)
        .then(|| range_value(location + visible - 1, 1))
        .flatten()
        .and_then(|last| element.query("AXBoundsForRange", &last).ok())
        .and_then(|value| rect_of(&value))
        .unwrap_or_else(|| last_line(&bounds));
    Some(Area { bounds, end })
}

/// 光标下整段都被选中的那个元素（三击选段时用它的边框避开已选文字）。
fn covered_block(hit: &Element, text: &str) -> Option<Rect> {
    let value = hit.string("AXValue").ok()?;
    let value = value.trim();
    (!value.is_empty() && text.contains(value)).then(|| hit.rect("AXFrame")).flatten()
}

pub fn read(at: Option<(f64, f64)>) -> Reading {
    if !unsafe { AXIsProcessTrusted() } {
        return Reading::NoPermission;
    }
    let Some(app) = foreground() else { return Reading::Unsupported { try_copy: false } };
    let pid = app.processIdentifier();
    let Some(root) = Element::application(pid) else { return Reading::Unsupported { try_copy: true } };
    let first_time = WARMED.lock().unwrap_or_else(|e| e.into_inner()).insert(pid);
    // Chromium 见到有人读应用的角色才打开网页的无障碍树；Electron 认这个属性，其他应用会忽略
    let _ = root.string("AXRole");
    if first_time {
        let (name, on) = (CFString::new("AXManualAccessibility"), CFBoolean::true_value());
        unsafe { AXUIElementSetAttributeValue(root.raw(), name.as_concrete_TypeRef(), on.as_CFTypeRef()) };
    }
    let attempts = if first_time { WARM_UP_ATTEMPTS } else { 1 };
    let mut reading = Reading::Unsupported { try_copy: true };
    for attempt in 0..attempts {
        if attempt > 0 {
            std::thread::sleep(WARM_UP_INTERVAL);
        }
        reading = read_once(&root, at);
        if matches!(reading, Reading::Selected { .. } | Reading::Protected) {
            return reading;
        }
    }
    match reading {
        // 接口问不出焦点在哪时，用系统的「安全输入」兜住密码框，不去模拟复制
        Reading::Unsupported { .. } if unsafe { IsSecureEventInputEnabled() } => Reading::Protected,
        // 网页里嵌的 PDF、超长代码选区会漏报；⌘C 在没有选区时没有副作用
        Reading::Empty { .. } => Reading::Empty { try_copy: is_chromium(&app) },
        other => other,
    }
}

fn read_once(root: &Element, at: Option<(f64, f64)>) -> Reading {
    let focused = root.element("AXFocusedUIElement");
    if focused.as_ref().is_some_and(Element::is_password) {
        return Reading::Protected;
    }
    let hit = at.and_then(|point| root.at(point));
    let mut supported = false;
    let mut found = None;
    if let Some(focused) = &focused {
        match selection_of(focused) {
            Ok(Some(selection)) => found = Some(selection),
            Ok(None) => supported = true,
            Err(()) => {}
        }
    }
    // 焦点不在正文上（预览、部分阅读器）：从光标下的元素往上找
    let mut current = hit.as_ref().map(|hit| Element(hit.0.clone()));
    for _ in 0..ANCESTORS {
        if found.is_some() {
            break;
        }
        let Some(element) = current else { break };
        if element.is_password() {
            return Reading::Protected;
        }
        match selection_of(&element) {
            Ok(Some(selection)) => found = Some(selection),
            Ok(None) => supported = true,
            Err(()) => {}
        }
        current = element.element("AXParent");
    }
    match found {
        Some((text, area)) => {
            let block = if area.is_none() { hit.and_then(|hit| covered_block(&hit, &text)) } else { None };
            Reading::Selected { text, area, block }
        }
        None if supported => Reading::Empty { try_copy: false },
        None => Reading::Unsupported { try_copy: true },
    }
}

/// Chrome 系浏览器与 Electron 应用：包里带着各自的框架。
fn is_chromium(app: &NSRunningApplication) -> bool {
    let Some(path) = app.bundleURL().and_then(|url| url.path()) else { return false };
    let frameworks = std::path::Path::new(&path.to_string()).join("Contents/Frameworks");
    std::fs::read_dir(frameworks).into_iter().flatten().flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        name.starts_with("Electron Framework")
            || (name.ends_with(" Framework.framework")
                && ["Chrome", "Chromium", "Edge", "Brave", "Vivaldi", "Arc"].iter().any(|brand| name.contains(brand)))
    })
}

fn foreground() -> Option<objc2::rc::Retained<NSRunningApplication>> {
    NSWorkspace::sharedWorkspace().frontmostApplication().filter(|app| app.processIdentifier() > 0)
}

fn info(app: &NSRunningApplication) -> Option<AppInfo> {
    let pid = u32::try_from(app.processIdentifier()).ok()?;
    let name = app.localizedName().map(|name| name.to_string());
    let id = app.bundleIdentifier().map(|id| id.to_string()).or_else(|| name.clone())?;
    Some(AppInfo { name: name.unwrap_or_else(|| id.clone()), id, pid })
}

pub fn foreground_app() -> Option<AppInfo> {
    info(&*foreground()?)
}

pub fn running_apps() -> Vec<AppInfo> {
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter_map(|app| info(&app))
        .collect()
}

/// 只持有 AX 元素的不可变引用做 CFEqual 比较，不跨线程操作 UI。
#[derive(PartialEq)]
struct Identity(CFType);
impl Eq for Identity {}
// 安全性：仅封装 AXUIElement（不对外暴露 CFType）；跨线程只做 CFEqual、引用计数。
unsafe impl Send for Identity {}
unsafe impl Sync for Identity {}

#[derive(Clone, PartialEq, Eq)]
pub struct EditTarget {
    pid: i32,
    window: std::sync::Arc<Identity>,
    field: std::sync::Arc<Identity>,
    offset: isize,
    length: isize,
}

pub fn edit_target(expected: &str) -> Option<EditTarget> {
    if !unsafe { AXIsProcessTrusted() } || unsafe { IsSecureEventInputEnabled() } {
        return None;
    }
    let pid = foreground()?.processIdentifier();
    let root = Element::application(pid)?;
    let window = root.element("AXFocusedWindow")?;
    let field = root.element("AXFocusedUIElement")?;
    if field.is_password() || field.element("AXWindow")?.0 != window.0 {
        return None;
    }
    let mut writable = false;
    let name = CFString::new("AXSelectedText");
    let status = unsafe { AXUIElementIsAttributeSettable(field.raw(), name.as_concrete_TypeRef(), &mut writable) };
    if status != 0 || !writable {
        return None;
    }
    let range = field.attribute("AXSelectedTextRange").ok()?;
    let RawRange { location, length } = ax_value(&range, AX_VALUE_CF_RANGE)?;
    let text = field.attribute("AXSelectedText").ok()?.downcast::<CFString>()?.to_string();
    if location < 0 || length < 0 || !crate::selection_matches(expected, &text, length == 0) {
        return None;
    }
    Some(EditTarget {
        pid,
        window: std::sync::Arc::new(Identity(window.0)),
        field: std::sync::Arc::new(Identity(field.0)),
        offset: location,
        length,
    })
}

#[cfg(test)]
mod tests {
    use super::take_paragraph;

    #[test]
    fn 按段落切分_末段可以只选一半_对不上就放弃() {
        let text = "标题第一段第二";
        let (first, rest) = take_paragraph(text, "标题").unwrap();
        assert_eq!((first, rest), ("标题", "第一段第二"));
        let (_, rest) = take_paragraph(rest, "第一段").unwrap();
        assert_eq!(take_paragraph(rest, "第二段还没选完"), Some(("第二", "")));
        assert_eq!(take_paragraph(text, "别的内容"), None);
        assert_eq!(take_paragraph(text, ""), None, "空段会原地打转");
    }
}
