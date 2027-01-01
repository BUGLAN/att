//! 浮在别的应用上方的小窗口（录音胶囊、划词图标、翻译悬浮窗、剪贴板悬浮框）共用的窗口行为。
//!
//! macOS 上有三件事 Tauri 没有提供，都要直接调系统接口：
//! - 点击不激活本应用（[`prepare`]）；
//! - 别的应用全屏时也能显示（[`prepare`]）。系统只放行「非激活面板」，看的是窗口 `styleMask` 里的对应标记，
//!   而 tao 建的是普通 `NSWindow`，不允许设置这个标记，所以改为在读取 `styleMask` 时补上（Electron 的
//!   `type: 'panel'` 是同一个做法）。只加 `FullScreenAuxiliary` 集合行为没有用；
//! - 只接收键盘、不激活本应用（[`take_keyboard`]）：激活会让前台变成本应用。

#[cfg(target_os = "macos")]
pub(crate) use macos::{give_back_keyboard, prepare, take_keyboard};
#[cfg(not(target_os = "macos"))]
pub(crate) use other::{give_back_keyboard, prepare, take_keyboard};

use crate::clipboard_panel::AppRef;

/// 把键盘还给原来的应用，窗口继续显示但不再接收键盘。
pub(crate) fn release_keyboard(window: &tauri::WebviewWindow, previous: AppRef) {
    give_back_keyboard(window, previous);
    let _ = window.set_focusable(false);
}

/// 键盘在某个悬浮窗口里。macOS 上这时前台仍是别的应用，按前台判断输出目标和取词来源会认错。
#[cfg(target_os = "macos")]
pub(crate) fn holds_keyboard() -> bool {
    crate::translate::panel::has_focus() || crate::clipboard_panel::has_keyboard()
}

#[cfg(target_os = "macos")]
mod macos {
    use crate::clipboard_panel::AppRef;
    use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
    use objc2::{ffi, msg_send, sel};
    use std::ffi::c_void;
    use std::sync::Once;

    /// `NSWindowStyleMaskNonactivatingPanel`
    const NONACTIVATING_PANEL: usize = 1 << 7;
    /// `NSWindowCollectionBehaviorFullScreenAuxiliary`
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
    /// 关联对象的键：只用它的地址，标记「这是悬浮窗口」
    static MARK: u8 = 0;

    fn mark() -> *const c_void {
        (&raw const MARK).cast()
    }

    fn is_overlay(window: &AnyObject) -> bool {
        !unsafe { ffi::objc_getAssociatedObject(window, mark()) }.is_null()
    }

    fn ns_window_class() -> &'static AnyClass {
        AnyClass::get(c"NSWindow").expect("系统必有 NSWindow")
    }

    extern "C-unwind" fn style_mask(window: &AnyObject, _: Sel) -> usize {
        let mask: usize = unsafe { msg_send![super(window, ns_window_class()), styleMask] };
        if is_overlay(window) {
            mask | NONACTIVATING_PANEL
        } else {
            mask
        }
    }

    /// 别处按「读出来再改」的方式设置时会带上补的标记，普通窗口设这个标记会被系统拒绝，先去掉。
    extern "C-unwind" fn set_style_mask(window: &AnyObject, _: Sel, mask: usize) {
        let mask = if is_overlay(window) { mask & !NONACTIVATING_PANEL } else { mask };
        unsafe { msg_send![super(window, ns_window_class()), setStyleMask: mask] }
    }

    /// 给 tao 的窗口类加上面两个方法；没打标记的窗口（主窗口）行为不变。
    ///
    /// 加在类上，而不是逐个窗口换成子类：WebKit 会用 KVO 观察窗口，KVO 自己也靠换类实现，两边会互相覆盖。
    fn install(class: *const AnyClass) {
        static INSTALLED: Once = Once::new();
        INSTALLED.call_once(|| {
            let (getter, setter) = unsafe {
                (
                    std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel) -> usize, Imp>(style_mask),
                    std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, usize), Imp>(set_style_mask),
                )
            };
            let class = class.cast_mut();
            let added = unsafe {
                ffi::class_addMethod(class, sel!(styleMask), getter, c"Q@:".as_ptr()).as_bool()
                    && ffi::class_addMethod(class, sel!(setStyleMask:), setter, c"v@:Q".as_ptr()).as_bool()
            };
            if !added {
                tracing::error!("窗口类已有自己的 styleMask，悬浮窗口无法显示在全屏应用上方");
            }
        });
    }

    /// 创建后、第一次显示前调用：点击不激活本应用，并且能显示在全屏应用上方。
    ///
    /// `focusable(false)` 只管键盘焦点，普通窗口被点一下仍会把应用带到前台，这里设面板内部用的同一个开关
    /// （2026-12 实测：不设时点击后前台变成本应用，设了以后前台不变、点击照常收到）。
    pub(crate) fn prepare(window: &tauri::WebviewWindow) {
        let Ok(ns_window) = window.ns_window() else { return };
        let ns_window = ns_window as *mut AnyObject;
        unsafe {
            // `class` 而不是 object_getClass：有 KVO 观察者时后者是 KVO 的临时子类
            let class: *const AnyClass = msg_send![ns_window, class];
            install(class);
            // 值只要非空即可，用类对象免去管理生命周期
            let value = class.cast_mut().cast::<AnyObject>();
            ffi::objc_setAssociatedObject(ns_window, mark(), value, ffi::OBJC_ASSOCIATION_ASSIGN);
            // 系统在设置集合行为时才按 styleMask 重算窗口能进哪些空间，所以要在打标记之后设，而且值要有变化
            let behavior: usize = msg_send![ns_window, collectionBehavior];
            let _: () = msg_send![ns_window, setCollectionBehavior: behavior | FULL_SCREEN_AUXILIARY];
            let supported: bool = msg_send![ns_window, respondsToSelector: sel!(_setPreventsActivation:)];
            if supported {
                let _: () = msg_send![ns_window, _setPreventsActivation: true];
            } else {
                tracing::error!("系统不支持「点击不激活」，点悬浮窗会抢走前台焦点");
            }
        }
    }

    /// 让窗口接收键盘，前台仍是原来的应用。不能用 `set_focus`：它会激活本应用。
    pub(crate) fn take_keyboard(window: &tauri::WebviewWindow) {
        let _ = window.set_focusable(true);
        // tao 的 show 就是 makeKeyAndOrderFront，窗口可聚焦时随即成为键盘窗口
        let _ = window.show();
    }

    /// 把键盘还回去，窗口是否隐藏由调用方决定。前台一直是原来的应用，再激活它不会有任何变化，要由本应用让出来。
    pub(crate) fn give_back_keyboard(window: &tauri::WebviewWindow, _previous: AppRef) {
        let _ = window.run_on_main_thread(|| {
            let Some(class) = AnyClass::get(c"NSApplication") else { return };
            unsafe {
                let app: *mut AnyObject = msg_send![class, sharedApplication];
                let _: () = msg_send![app, deactivate];
            }
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod other {
    use crate::clipboard_panel::{activate, AppRef};

    /// Windows 上 `focusable(false)`（WS_EX_NOACTIVATE）已经同时管住了激活，置顶窗口也能盖住全屏应用。
    pub(crate) fn prepare(_: &tauri::WebviewWindow) {}

    pub(crate) fn take_keyboard(window: &tauri::WebviewWindow) {
        let _ = window.set_focusable(true);
        let _ = window.set_focus();
    }

    pub(crate) fn give_back_keyboard(_: &tauri::WebviewWindow, previous: AppRef) {
        activate(previous);
    }
}
