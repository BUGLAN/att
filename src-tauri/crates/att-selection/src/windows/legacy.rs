//! MSAA 的标准 accSelection 返回对象。少数提供方扩展返回 BSTR，只有该形式能直接作为选中文字。
//! 不读取 accName、accValue 或 Legacy.CurrentValue，它们可能包含整个控件的内容。

use super::{optional, Block, Check, Found, Method, Target};
use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::IDispatch;

use windows::Win32::System::Variant::{VARIANT, VT_BSTR, VT_DISPATCH, VT_EMPTY, VT_I4, VT_NULL};
use windows::Win32::UI::Accessibility::{
    AccessibleObjectFromWindow, IAccessible, IUIAutomationElement, IUIAutomationLegacyIAccessiblePattern,
    UIA_LegacyIAccessiblePatternId, ROLE_SYSTEM_DOCUMENT, ROLE_SYSTEM_STATICTEXT, ROLE_SYSTEM_TEXT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{OBJID_CLIENT, STATE_SYSTEM_PROTECTED};

fn check_state(state: u32) -> Check<()> {
    if state & STATE_SYSTEM_PROTECTED != 0 {
        return Err(Block::Sensitive);
    }
    Ok(())
}

fn text_role(role: u32) -> bool {
    matches!(role, ROLE_SYSTEM_TEXT | ROLE_SYSTEM_STATICTEXT | ROLE_SYSTEM_DOCUMENT)
}

pub(super) fn pattern(
    element: &IUIAutomationElement,
    leaf: bool,
    found: &mut Found,
) -> Check<Option<IUIAutomationLegacyIAccessiblePattern>> {
    unsafe {
        let Some(pattern) = optional(
            element.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId),
        )?
        else {
            return Ok(None);
        };
        if let Some(state) = optional(pattern.CurrentState())? {
            check_state(state)?;
        }
        if leaf {
            found.text |= optional(pattern.CurrentRole())?.is_some_and(text_role);
        }
        Ok(Some(pattern))
    }
}

pub(super) fn read(pattern: &IUIAutomationLegacyIAccessiblePattern, found: &mut Found) -> Check<()> {
    unsafe {
        // 非零子 ID 的 IAccessible 属于父节点，不能把兄弟节点的选区当作焦点选区。
        if optional(pattern.CurrentChildId())? == Some(0) {
            if let Some(acc) = optional(pattern.GetIAccessible())? {
                return inspect(&acc, Method::Legacy, found);
            }
        }
        if let Some(items) = optional(pattern.GetCurrentSelection())? {
            found.object |= optional(items.Length())?.is_some_and(|n| n > 0);
        }
    }
    Ok(())
}

pub(super) fn from_window(target: Target, found: &mut Found) -> Check<()> {
    let focus = target.focus;
    for hwnd in [focus, target.window] {
        if hwnd == 0 {
            continue;
        }
        let mut raw = std::ptr::null_mut();
        unsafe {
            optional(AccessibleObjectFromWindow(HWND(hwnd as _), OBJID_CLIENT as u32, &IAccessible::IID, &mut raw))?;
            if !raw.is_null() {
                let acc = IAccessible::from_raw(raw);
                inspect(&acc, Method::Msaa, found)?;
            }
        }
        if found.selection.is_some() || found.object || focus == target.window {
            break;
        }
    }
    Ok(())
}

fn inspect(acc: &IAccessible, method: Method, found: &mut Found) -> Check<()> {
    let child = VARIANT::from(0i32);
    unsafe {
        if !safe_state(acc, &child)? {
            return Ok(());
        }
        if let Some(focus) = optional(acc.accFocus())? {
            if !safe_child(acc, &focus)? {
                return Ok(());
            }
        }
        if let Some(role) = optional(acc.get_accRole(&child))? {
            found.text |= u32::try_from(&role).is_ok_and(text_role);
        }
        if let Some(selection) = optional(acc.accSelection())? {
            if safe_child(acc, &selection)? {
                classify(&selection, method, found);
            } else {
                found.object = true;
            }
        }
    }
    Ok(())
}

fn safe_state(acc: &IAccessible, child: &VARIANT) -> Check<bool> {
    let Some(state) = optional(unsafe { acc.get_accState(child) })? else { return Ok(false) };
    if state.vt() != VT_I4 {
        return Ok(false);
    }
    check_state(unsafe { state.Anonymous.Anonymous.Anonymous.lVal } as u32)?;
    Ok(true)
}

fn safe_child(acc: &IAccessible, value: &VARIANT) -> Check<bool> {
    match value.vt() {
        VT_I4 => safe_state(acc, value),
        VT_DISPATCH => {
            let Some(dispatch) = optional(IDispatch::try_from(value))? else { return Ok(false) };
            let Some(child) = optional(dispatch.cast::<IAccessible>())? else { return Ok(false) };
            safe_state(&child, &VARIANT::from(0i32))
        }
        _ => Ok(true),
    }
}

fn classify(selection: &VARIANT, method: Method, found: &mut Found) {
    match selection.vt() {
        VT_EMPTY | VT_NULL => {}
        VT_BSTR => {
            // 只在类型完全匹配时借用 BSTR，保留内嵌的零字符；VARIANT 析构负责释放。
            let text = unsafe { selection.Anonymous.Anonymous.Anonymous.bstrVal.to_string() };
            let clean = text.replace('\u{fffc}', "");
            if !clean.trim().is_empty() {
                found.selection = Some((clean, None, method));
            } else if text.contains('\u{fffc}') {
                found.object = true;
            }
        }
        // 子 ID、IDispatch、枚举与数组都是对象选择，不能据此发送快捷键。
        _ => found.object = true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 只有选区自身的字符串能取词() {
        let mut found = Found::default();
        classify(&VARIANT::from("甲\0乙\u{fffc}"), Method::Legacy, &mut found);
        assert_eq!(found.selection, Some(("甲\0乙".into(), None, Method::Legacy)));
        for value in [VARIANT::from(0i32), VARIANT::from(1i32), VARIANT::from("\u{fffc}")] {
            let mut found = Found::default();
            classify(&value, Method::Msaa, &mut found);
            assert!(found.selection.is_none() && found.object);
        }
    }

    #[test]
    fn 保护位与其他状态并存也拒绝() {
        assert_eq!(check_state(STATE_SYSTEM_PROTECTED | 4), Err(Block::Sensitive));
    }
}
