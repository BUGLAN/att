//! 屏幕与窗口的坐标换算。全局坐标与 att-selection 一致：macOS 是点，Windows 是物理像素。

use att_selection::Rect;
use tauri::AppHandle;

/// 某个点所在的屏幕。
#[derive(Debug, Clone, Copy)]
pub(super) struct Screen {
    /// 工作区（不含菜单栏、任务栏）
    pub work: Rect,
    /// 一个逻辑像素对应几个坐标单位
    pub unit: f64,
}

pub(super) fn screen_at(app: &AppHandle, point: (f64, f64)) -> Option<Screen> {
    let monitor =
        app.monitor_from_point(point.0, point.1).ok().flatten().or_else(|| app.primary_monitor().ok().flatten())?;
    let scale = monitor.scale_factor();
    let area = monitor.work_area();
    // macOS：显示器的物理坐标是按各自缩放放大过的，除回去才是全局坐标；Windows 的物理坐标就是全局坐标
    let (unit, to_global) = if cfg!(target_os = "macos") { (1.0, 1.0 / scale) } else { (scale, 1.0) };
    let work = Rect::new(
        area.position.x as f64 * to_global,
        area.position.y as f64 * to_global,
        area.size.width as f64 * to_global,
        area.size.height as f64 * to_global,
    );
    Some(Screen { work, unit })
}

/// 把窗口放到 `frame`（全局坐标）。
pub(super) fn set_frame(window: &tauri::WebviewWindow, frame: &Rect) -> bool {
    #[cfg(target_os = "macos")]
    {
        let size = window.set_size(tauri::LogicalSize::new(frame.width, frame.height));
        let position = window.set_position(tauri::LogicalPosition::new(frame.x, frame.y));
        size.is_ok() && position.is_ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let position = tauri::PhysicalPosition::new(frame.x.round() as i32, frame.y.round() as i32);
        // 先挪过去：跨到不同缩放的屏幕时系统会按新缩放改一次窗口大小，之后再定尺寸，最后把位置摆正
        let moved = window.set_position(position);
        let size = window.set_size(tauri::PhysicalSize::new(frame.width.round() as u32, frame.height.round() as u32));
        let placed = window.set_position(position);
        moved.is_ok() && size.is_ok() && placed.is_ok()
    }
}
