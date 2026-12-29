//! 鼠标选择手势：哪些操作可能选中了文字，以及应用不给坐标时按手势估计选区位置。

use crate::geometry::{Area, Rect};

/// 按下到松开移动超过这么远（逻辑像素）算拖选。
const DRAG_DISTANCE: f64 = 4.0;
/// 估计选区时一行文字的半高（逻辑像素）。
const HALF_LINE: f64 = 14.0;

/// 一次按下到松开；坐标是全局坐标。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gesture {
    pub from: (f64, f64),
    pub to: (f64, f64),
    /// 连击次数：1 单击、2 双击选词、3 三击选段
    pub clicks: u32,
    /// 按着 Shift 点击会扩展选区
    pub shift: bool,
}

impl Gesture {
    /// 可能选中了文字：拖选、双击、三击、Shift 点击。`unit` 是一个逻辑像素对应几个坐标单位。
    pub fn may_select(&self, unit: f64) -> bool {
        self.clicks >= 2 || self.shift || self.distance() >= DRAG_DISTANCE * unit
    }

    fn distance(&self) -> f64 {
        (self.to.0 - self.from.0).hypot(self.to.1 - self.from.1)
    }

    /// 按起止点估计选区：起止点就是选区两端，末尾取靠下的那一端（同一行取靠右的）。
    pub fn area(&self, unit: f64) -> Area {
        let half = HALF_LINE * unit;
        let (from, to) = (self.from, self.to);
        let one_line = (from.1 - to.1).abs() < half;
        let end = match (one_line, from.1 > to.1) {
            (true, _) => (from.0.max(to.0), (from.1 + to.1) / 2.0),
            (false, true) => from,
            (false, false) => to,
        };
        let (left, right) = (from.0.min(to.0), from.0.max(to.0));
        let (top, bottom) = (from.1.min(to.1) - half, from.1.max(to.1) + half);
        Area {
            bounds: Rect::new(left, top, right - left, bottom - top),
            end: Rect::new(end.0, end.1 - half, 0.0, half * 2.0),
        }
    }
}

/// 只知道光标位置时的选区估计。
pub fn area_at(point: (f64, f64), unit: f64) -> Area {
    Gesture { from: point, to: point, clicks: 1, shift: false }.area(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesture(from: (f64, f64), to: (f64, f64), clicks: u32) -> Gesture {
        Gesture { from, to, clicks, shift: false }
    }

    #[test]
    fn 拖选双击三击可能选中文字_单击不算() {
        assert!(gesture((10.0, 10.0), (60.0, 10.0), 1).may_select(1.0));
        assert!(gesture((10.0, 10.0), (10.0, 10.0), 2).may_select(1.0));
        assert!(gesture((10.0, 10.0), (10.0, 10.0), 3).may_select(1.0));
        assert!(!gesture((10.0, 10.0), (12.0, 11.0), 1).may_select(1.0), "点一下手抖");
        assert!(!gesture((10.0, 10.0), (16.0, 10.0), 1).may_select(2.0), "200% 缩放按物理像素放大");
        assert!(Gesture { shift: true, ..gesture((10.0, 10.0), (10.0, 10.0), 1) }.may_select(1.0));
    }

    #[test]
    fn 估计选区_反向拖选末尾仍在下方那一端() {
        let down = gesture((300.0, 100.0), (120.0, 180.0), 1).area(1.0);
        let up = gesture((120.0, 180.0), (300.0, 100.0), 1).area(1.0);
        assert_eq!(down, up);
        assert_eq!((down.end.right(), down.end.bottom()), (120.0, 194.0));
        assert_eq!((down.bounds.y, down.bounds.bottom()), (86.0, 194.0));
    }

    #[test]
    fn 估计选区_同一行末尾取靠右的() {
        let area = gesture((300.0, 100.0), (120.0, 103.0), 1).area(1.0);
        assert_eq!(area.end.right(), 300.0);
        assert_eq!(area_at((50.0, 60.0), 2.0).end.bottom(), 88.0);
    }
}
