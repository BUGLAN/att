//! macOS：通过辅助功能接口（AXUIElement）读取前台应用的选区。
//!
//! 先问焦点控件，再沿鼠标命中路径找选区。仅报告可用的复制动作，探测阶段不执行。
//! 部分控件按需建树、只提供字符范围或 text marker，也可能只给文字不给坐标。

mod menu;
pub use menu::copy_menu;

use crate::geometry::{Area, Rect};
use crate::{AppInfo, CopyRoute, Hint, Method, Probe, Reading};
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
const AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25205;
const PROBE_BUDGET: Duration = Duration::from_millis(600);
const RETRY_INTERVAL: Duration = Duration::from_millis(35);

/// 应用无响应时单次询问最多等这么久。
const MESSAGING_TIMEOUT: f32 = 0.18;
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
        Self::from_value(unsafe { CFType::wrap_under_create_rule(raw) })
    }

    fn from_value(value: CFType) -> Option<Self> {
        if value.type_of() != unsafe { AXUIElementGetTypeID() } {
            return None;
        }
        // AX 超时只作用于当前引用，不会被子元素继承。
        let element = Self(value);
        unsafe { AXUIElementSetMessagingTimeout(element.raw(), MESSAGING_TIMEOUT) };
        Some(element)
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

    fn boolean(&self, name: &str) -> Option<bool> {
        self.attribute(name).ok()?.downcast::<CFBoolean>().map(bool::from)
    }

    fn is_password(&self) -> bool {
        // 属性不适用很常见，但通信失败时不能把未知的密码状态当成安全。
        match self.string("AXSubrole") {
            Ok(subrole) if subrole == "AXSecureTextField" => return true,
            Err(status) if !matches!(status, AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE) => return true,
            _ => {}
        }
        self.boolean("AXProtectedContent") == Some(true)
    }

    fn selected_range(&self) -> Option<(CFType, RawRange)> {
        let value = self.attribute("AXSelectedTextRange").ok()?;
        let range: RawRange = ax_value(&value, AX_VALUE_CF_RANGE)?;
        range.valid().then_some((value, range))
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

impl RawRange {
    fn valid(&self) -> bool {
        self.location >= 0 && self.length >= 0 && self.location.checked_add(self.length).is_some()
    }
}

fn range_value(location: isize, length: isize) -> Option<CFType> {
    let range = CFRange { location, length };
    let raw = unsafe { AXValueCreate(AX_VALUE_CF_RANGE, (&range as *const CFRange).cast()) };
    (!raw.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(raw) })
}

struct Selection {
    text: String,
    area: Option<Area>,
    method: Method,
}

/// 有的控件只支持范围查询。绝不把整个 AXValue 当作选中文字。
fn selection_of(element: &Element, supported: &mut bool) -> Option<Selection> {
    let plain = element.string("AXSelectedText");
    let range = element.selected_range();
    *supported |= range.is_some() || matches!(plain, Ok(_) | Err(AX_ERROR_NO_VALUE));
    let mut text = plain.unwrap_or_default();
    if text.is_empty() {
        if let Some((value, range)) = &range {
            if range.length > 0 {
                text = element
                    .query("AXStringForRange", value)
                    .ok()
                    .and_then(|value| value.downcast::<CFString>())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
            }
        }
    }
    if !text.trim().is_empty() {
        let area = range.as_ref().and_then(|(value, range)| range_area(element, &text, value, range));
        let text =
            range.as_ref().and_then(|(_, range)| with_paragraphs(element, &text, range.location)).unwrap_or(text);
        return Some(Selection { text, area, method: Method::Ax });
    }
    let marker = element.attribute("AXSelectedTextMarkerRange");
    *supported |= matches!(marker, Ok(_) | Err(AX_ERROR_NO_VALUE));
    let marker = marker.ok()?;
    let text = element.query("AXStringForTextMarkerRange", &marker).ok()?.downcast::<CFString>()?.to_string();
    if text.trim().is_empty() {
        return None;
    }
    let bounds = element.query("AXBoundsForTextMarkerRange", &marker).ok().and_then(|value| rect_of(&value));
    let area = bounds.map(|bounds| Area { bounds, end: last_line(&bounds) });
    Some(Selection { text, area, method: Method::Marker })
}

/// Chromium 把跨段的选区首尾相接成一行：按段落逐段取一遍，用换行连起来。
/// 逐段拼接必须与原文完全一致才采用，否则返回 None。
fn with_paragraphs(element: &Element, text: &str, location: isize) -> Option<String> {
    if text.contains('\n') {
        return None;
    }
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
fn range_area(element: &Element, text: &str, value: &CFType, range: &RawRange) -> Option<Area> {
    let RawRange { location, length } = *range;
    let bounds = element.query("AXBoundsForRange", value).ok().and_then(|value| rect_of(&value))?;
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
    if hit.string("AXRole").as_deref() != Ok("AXStaticText") {
        return None;
    }
    let value = hit.string("AXValue").ok()?;
    let value = value.trim();
    (!value.is_empty() && text.contains(value)).then(|| hit.rect("AXFrame")).flatten()
}

fn role_hint(role: &str) -> Hint {
    match role {
        "AXSecureTextField" => Hint::Sensitive,
        "AXTextField" | "AXTextArea" | "AXStaticText" | "AXWebArea" | "AXSearchField" => Hint::Text,
        "AXButton"
        | "AXCheckBox"
        | "AXRadioButton"
        | "AXSlider"
        | "AXImage"
        | "AXIcon"
        | "AXMenu"
        | "AXMenuItem"
        | "AXMenuBarItem"
        | "AXPopUpButton"
        | "AXScrollBar"
        | "AXRow"
        | "AXCell"
        | "AXTable"
        | "AXOutline"
        | "AXList"
        | "AXToolbar"
        | "AXTabGroup"
        | "AXTab"
        | "AXFile"
        | "AXDisclosureTriangle" => Hint::NonText,
        _ => Hint::Unknown,
    }
}

struct ElementPath {
    nodes: Vec<Element>,
    hint: Hint,
}

impl ElementPath {
    /// 先检查命中点和它的上级，避免读取密码控件内部的普通文本节点。
    fn inspect(first: Option<Element>, deadline: Instant) -> Self {
        let mut path = Self { nodes: Vec::new(), hint: Hint::Unknown };
        let mut current = first;
        for _ in 0..ANCESTORS {
            let Some(element) = current else { break };
            if Instant::now() >= deadline {
                break;
            }
            if element.is_password() {
                path.hint = Hint::Sensitive;
                break;
            }
            let role = element.string("AXRole").unwrap_or_default();
            if matches!(role.as_str(), "AXApplication" | "AXWindow") {
                break;
            }
            let hint = role_hint(&role);
            if hint == Hint::Sensitive {
                path.hint = hint;
                break;
            }
            if path.hint == Hint::Unknown {
                path.hint = hint;
            }
            current = element.element("AXParent");
            path.nodes.push(element);
        }
        // 按钮、文件列表等可能挂在有历史选区的文档下，不能把上级选区算给它们。
        if path.hint == Hint::NonText {
            path.nodes.clear();
        }
        path
    }
}

fn blocked(reading: Reading, hint: Hint) -> Probe {
    Probe { reading, hint, copy: CopyRoute::None, method: Method::None }
}

fn same_app(pid: i32) -> bool {
    foreground().is_some_and(|app| app.processIdentifier() == pid)
}

pub fn probe(at: Option<(f64, f64)>) -> Probe {
    if !unsafe { AXIsProcessTrusted() } {
        return blocked(Reading::NoPermission, Hint::Sensitive);
    }
    if unsafe { IsSecureEventInputEnabled() } {
        return blocked(Reading::Protected, Hint::Sensitive);
    }
    let unknown = || blocked(Reading::Unsupported { try_copy: false }, Hint::Unknown);
    let Some(app) = foreground() else { return unknown() };
    let pid = app.processIdentifier();
    let Some(root) = Element::application(pid) else { return unknown() };
    let deadline = Instant::now() + PROBE_BUDGET;
    let first_time = WARMED.lock().unwrap_or_else(|e| e.into_inner()).insert(pid);
    // 部分无障碍树按需构建；不支持这个属性的应用会忽略它。
    let _ = root.string("AXRole");
    if first_time {
        let (name, on) = (CFString::new("AXManualAccessibility"), CFBoolean::true_value());
        unsafe { AXUIElementSetAttributeValue(root.raw(), name.as_concrete_TypeRef(), on.as_CFTypeRef()) };
    }
    let (attempts, interval) = if first_time { (WARM_UP_ATTEMPTS, WARM_UP_INTERVAL) } else { (2, RETRY_INTERVAL) };
    for attempt in 1..=attempts {
        if !same_app(pid) {
            return unknown();
        }
        if unsafe { IsSecureEventInputEnabled() } {
            return blocked(Reading::Protected, Hint::Sensitive);
        }
        let last = attempt == attempts || Instant::now() + interval >= deadline;
        let result = read_once(&root, at, deadline, last);
        if last
            || matches!(result.hint, Hint::Sensitive | Hint::NonText)
            || matches!(result.reading, Reading::Selected { .. })
            || Instant::now() + interval >= deadline
        {
            if !same_app(pid) {
                return unknown();
            }
            if unsafe { IsSecureEventInputEnabled() } {
                return blocked(Reading::Protected, Hint::Sensitive);
            }
            return result;
        }
        std::thread::sleep(interval);
    }
    unknown()
}

fn read_once(root: &Element, at: Option<(f64, f64)>, deadline: Instant, last: bool) -> Probe {
    let focus = ElementPath::inspect(root.element("AXFocusedUIElement"), deadline);
    let hit = ElementPath::inspect(at.and_then(|point| root.at(point)), deadline);
    if [focus.hint, hit.hint].contains(&Hint::Sensitive) {
        return blocked(Reading::Protected, Hint::Sensitive);
    }
    if Instant::now() >= deadline {
        return blocked(Reading::Unsupported { try_copy: false }, Hint::Unknown);
    }
    let focused = focus.nodes.first();
    let mut supported = false;
    // 先问焦点自身，再问光标路径；焦点是正文内部节点时，其上级也可能持有选区。
    let candidates = focused.into_iter().chain(hit.nodes.iter()).chain(focus.nodes.iter().skip(1));
    let mut visited = Vec::new();
    for element in candidates {
        if Instant::now() >= deadline {
            break;
        }
        if visited.contains(&element.0) {
            continue;
        }
        visited.push(element.0.clone());
        if let Some(Selection { text, area, method }) = selection_of(element, &mut supported) {
            let block = if area.is_none() { hit.nodes.first().and_then(|hit| covered_block(hit, &text)) } else { None };
            let reading = Reading::Selected { text, area, block };
            return Probe { reading, hint: Hint::Text, copy: CopyRoute::None, method };
        }
    }
    let hint = if [focus.hint, hit.hint].contains(&Hint::NonText) {
        Hint::NonText
    } else if supported || [focus.hint, hit.hint].contains(&Hint::Text) {
        Hint::Text
    } else {
        Hint::Unknown
    };
    // 鼠标下的文本不足以证明复制命令会落在该控件上，只用焦点自身判定。
    let copy = if last && hint == Hint::Text && Instant::now() < deadline {
        focused.map_or(CopyRoute::None, |field| menu::candidate(root, field, deadline).0)
    } else {
        CopyRoute::None
    };
    let try_copy = copy != CopyRoute::None;
    let reading = if supported { Reading::Empty { try_copy } } else { Reading::Unsupported { try_copy } };
    Probe { reading, hint, copy, method: Method::None }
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
    if field.is_password()
        || field.string("AXRole").ok()? == "AXSecureTextField"
        || field.element("AXWindow")?.0 != window.0
    {
        return None;
    }
    let mut writable = false;
    let name = CFString::new("AXSelectedText");
    let status = unsafe { AXUIElementIsAttributeSettable(field.raw(), name.as_concrete_TypeRef(), &mut writable) };
    if status != 0 || !writable {
        return None;
    }
    let (_, RawRange { location, length }) = field.selected_range()?;
    let text = field.attribute("AXSelectedText").ok()?.downcast::<CFString>()?.to_string();
    if !crate::selection_matches(expected, &text, length == 0) {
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
    use super::*;

    #[test]
    fn 非法选区范围不查询文字或坐标() {
        assert!(RawRange { location: 0, length: 0 }.valid());
        assert!(RawRange { location: 4, length: 3 }.valid());
        assert!(!RawRange { location: -1, length: 1 }.valid());
        assert!(!RawRange { location: 0, length: -1 }.valid());
        assert!(!RawRange { location: isize::MAX, length: 1 }.valid());
    }

    #[test]
    fn 角色区分文本对象和未知容器() {
        assert_eq!(role_hint("AXSecureTextField"), Hint::Sensitive);
        assert_eq!(role_hint("AXTextArea"), Hint::Text);
        assert_eq!(role_hint("AXTable"), Hint::NonText);
        assert_eq!(role_hint("AXGroup"), Hint::Unknown);
    }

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
