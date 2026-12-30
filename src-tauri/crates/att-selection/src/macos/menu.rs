//! 只认「编辑」菜单里能够验证的复制动作。不打开菜单，不发送按键。

use super::*;
use core_foundation::array::CFArrayRef;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCopyActionNames(element: CFTypeRef, actions: *mut CFArrayRef) -> i32;
    fn AXUIElementPerformAction(element: CFTypeRef, action: CFStringRef) -> i32;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> i32;
}

fn edit_title(title: &str) -> bool {
    ["编辑", "編輯", "Edit", "編集", "편집", "Édition", "Bearbeiten", "Edición", "Modifica", "Editar", "Правка"]
        .contains(&title.trim())
}

fn copy_title(title: &str) -> bool {
    ["复制", "複製", "拷贝", "拷貝", "Copy", "コピー", "복사", "Copier", "Kopieren", "Copiar", "Copia", "Копировать"]
        .contains(&title.trim())
}

impl Element {
    fn children(&self, limit: usize) -> Vec<Element> {
        let Some(children) = self.attribute("AXChildren").ok().and_then(|a| a.downcast::<CFArray>()) else {
            return Vec::new();
        };
        // AXChildren 返回 CF 对象；先保留独立引用，再核对每个元素的类型。
        children
            .iter()
            .take(limit)
            .filter_map(|ptr| Self::from_value(unsafe { CFType::wrap_under_get_rule(*ptr) }))
            .collect()
    }

    fn can_press(&self) -> bool {
        let mut actions = std::ptr::null();
        let status = unsafe { AXUIElementCopyActionNames(self.raw(), &mut actions) };
        if status != 0 || actions.is_null() {
            return false;
        }
        // AXUIElementCopyActionNames 保证成员是 CFString。
        let actions = unsafe { CFArray::<CFString>::wrap_under_create_rule(actions) };
        actions.iter().any(|action| action.to_string() == "AXPress")
    }

    fn is_copy(&self) -> bool {
        // AX 菜单修饰键默认含 Command，0 表示没有其它修饰键。
        self.string("AXTitle").is_ok_and(|title| copy_title(&title))
            && self.string("AXRole").as_deref() == Ok("AXMenuItem")
            && self.string("AXMenuItemCmdChar").is_ok_and(|c| c.eq_ignore_ascii_case("c"))
            && self
                .attribute("AXMenuItemCmdModifiers")
                .ok()
                .and_then(|v| v.downcast::<CFNumber>())
                .and_then(|n| n.to_i64())
                == Some(0)
            && self.boolean("AXEnabled") == Some(true)
            && self.can_press()
    }
}

fn find_copy(bar: &Element, deadline: Instant) -> Option<Element> {
    let edit = bar
        .children(24)
        .into_iter()
        .take_while(|_| Instant::now() < deadline)
        .find(|item| item.string("AXTitle").is_ok_and(|title| edit_title(&title)))?;
    let menu = edit.children(1).into_iter().next()?;
    menu.children(64).into_iter().take_while(|_| Instant::now() < deadline).find(Element::is_copy)
}

fn text_evidence(role: &str, length: Option<isize>, marker: bool) -> bool {
    if role.is_empty() || matches!(role_hint(role), Hint::NonText | Hint::Sensitive) {
        return false;
    }
    match length {
        Some(length) => length > 0,
        // 网页可能持有非文本对象；没有文本范围或 marker 时，不靠网页容器本身放行。
        None => marker || (role != "AXWebArea" && role_hint(role) == Hint::Text),
    }
}

fn shortcut_allowed(role: &str, length: Option<isize>, no_bar: bool) -> bool {
    no_bar && matches!(role, "AXTextField" | "AXTextArea") && length.is_some_and(|length| length > 0)
}

pub(super) fn candidate(root: &Element, field: &Element, deadline: Instant) -> (CopyRoute, Option<Element>) {
    let role = field.string("AXRole").unwrap_or_default();
    let length = field.selected_range().map(|(_, range)| range.length);
    let marker = length.is_none() && field.attribute("AXSelectedTextMarkerRange").is_ok();
    let enabled = field.boolean("AXEnabled");
    if !text_evidence(&role, length, marker) || enabled == Some(false) || Instant::now() >= deadline {
        return (CopyRoute::None, None);
    }
    let bar = root.attribute("AXMenuBar");
    // 有菜单却无法确认复制动作时，不绕过禁用状态或改绑的快捷键。
    let no_bar = matches!(bar, Err(AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE));
    if shortcut_allowed(&role, length, no_bar)
        && enabled == Some(true)
        && root.element("AXFocusedUIElement").is_some_and(|now| now.0 == field.0)
        && !field.is_password()
        && Instant::now() < deadline
    {
        return (CopyRoute::Shortcut, None);
    }
    match bar.ok().and_then(Element::from_value).and_then(|bar| find_copy(&bar, deadline)) {
        Some(item) if Instant::now() < deadline => (CopyRoute::Menu, Some(item)),
        _ => (CopyRoute::None, None),
    }
}

/// 仅供用户主动触发的剪贴板事务调用。找不到已验证的动作时不执行任何操作。
pub fn copy_menu(pid: u32, current: impl Fn() -> bool) -> Result<bool, String> {
    let pid = i32::try_from(pid).map_err(|_| "目标应用无效")?;
    if !same_app(pid) || !unsafe { AXIsProcessTrusted() } || unsafe { IsSecureEventInputEnabled() } {
        return Err("无法确认前台应用或辅助功能权限，未复制".into());
    }
    let root = Element::application(pid).ok_or("无法访问目标应用")?;
    let deadline = Instant::now() + PROBE_BUDGET;
    let focus = ElementPath::inspect(root.element("AXFocusedUIElement"), deadline);
    if matches!(focus.hint, Hint::Sensitive | Hint::NonText) {
        return Ok(false);
    }
    let Some(field) = focus.nodes.first() else { return Ok(false) };
    let (CopyRoute::Menu, Some(item)) = candidate(&root, field, deadline) else { return Ok(false) };
    let mut owner = 0;
    let press = CFString::new("AXPress");
    if unsafe { AXUIElementGetPid(item.raw(), &mut owner) } != 0
        || owner != pid
        || root.element("AXFocusedUIElement").is_none_or(|now| now.0 != field.0)
        || field.is_password()
        || !same_app(pid)
        || !unsafe { AXIsProcessTrusted() }
        || unsafe { IsSecureEventInputEnabled() }
        || Instant::now() >= deadline
        || !current()
    {
        return Err("复制前目标或剪贴板已变化，未复制".into());
    }
    // AX 返回超时时动作仍可能已经执行，禁止重试。
    if unsafe { AXUIElementPerformAction(item.raw(), press.as_concrete_TypeRef()) } != 0 {
        return Err("无法执行菜单复制，请手动复制".into());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 未知对象或无选区不能靠菜单授权复制() {
        for role in ["AXWindow", "AXGroup", "AXButton", "AXSecureTextField", "AXImage", "AXRow"] {
            assert!(!text_evidence(role, None, false));
        }
        assert!(!text_evidence("AXTextField", Some(0), false));
        assert!(text_evidence("AXTextArea", Some(2), false));
        assert!(!text_evidence("AXWebArea", None, false));
        assert!(text_evidence("AXWebArea", None, true));
        assert!(!text_evidence("AXImage", Some(2), true));
        assert!(!text_evidence("AXSecureTextField", Some(2), true));
    }

    #[test]
    fn 仅无菜单的标准文本框且选区非空可尝试快捷键() {
        assert!(shortcut_allowed("AXTextArea", Some(2), true));
        assert!(!shortcut_allowed("AXTextArea", Some(2), false));
        assert!(!shortcut_allowed("AXTextArea", None, true));
        assert!(!shortcut_allowed("AXWebArea", Some(2), true));
    }

    #[test]
    fn 只接受精确的复制菜单标题() {
        assert!(edit_title("编辑") && edit_title("Edit"));
        assert!(!edit_title("Edit Link"));
        assert!(copy_title("拷贝") && copy_title("Copy"));
        assert!(!copy_title("拷贝链接") && !copy_title("Copy Image"));
    }
}
