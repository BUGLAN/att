//! 图标与悬浮窗的摆放（纯计算）。长度参数都已换成全局坐标的单位。

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }

    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.right() && y >= self.y && y <= self.bottom()
    }

    pub fn union(&self, other: &Rect) -> Rect {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Rect::new(x, y, self.right().max(other.right()) - x, self.bottom().max(other.bottom()) - y)
    }

    fn overlap(&self, other: &Rect) -> f64 {
        let width = self.right().min(other.right()) - self.x.max(other.x);
        let height = self.bottom().min(other.bottom()) - self.y.max(other.y);
        width.max(0.0) * height.max(0.0)
    }

    /// 应用给的坐标能不能用：有的应用只会返回零尺寸或无穷大的矩形。
    pub fn is_usable(&self) -> bool {
        [self.x, self.y, self.width, self.height].iter().all(|value| value.is_finite())
            && self.width >= 1.0
            && self.height >= 1.0
    }
}

/// 选区占的位置：`bounds` 是整个选区的外框，`end` 是末尾那一行（图标跟着它走）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub bounds: Rect,
    pub end: Rect,
}

/// 把 `value` 收进 `[low, high]`；放不下时贴着 `low`。
fn fit(value: f64, low: f64, high: f64) -> f64 {
    value.min(high).max(low)
}

/// 图标左上角：选区末尾正下方 `gap`；下方放不下就到整个选区上方，再不行贴在末尾右侧。始终在 `work` 里。
pub fn place_icon(area: &Area, size: f64, gap: f64, work: &Rect) -> (f64, f64) {
    let x = fit(area.end.right() - size / 2.0, work.x, work.right() - size);
    let below = area.end.bottom() + gap;
    if below + size <= work.bottom() {
        return (x, below.max(work.y));
    }
    let above = area.bounds.y - gap - size;
    if above >= work.y {
        return (x, above);
    }
    let beside = fit(area.end.right() + gap, work.x, work.right() - size);
    (beside, fit(area.end.y, work.y, work.bottom() - size))
}

/// 悬浮窗左上角：依次试选区的下、上、右、左，第一个放得下的为准；都放不下时取遮住选区最少的一个。
/// `edge` 是离 `work` 边缘的最小距离。
pub fn place_panel(area: &Area, size: (f64, f64), gap: f64, edge: f64, work: &Rect) -> (f64, f64) {
    let (width, height) = size;
    let bounds = &area.bounds;
    let (left, right) = (work.x + edge, work.right() - edge - width);
    let (top, bottom) = (work.y + edge, work.bottom() - edge - height);
    let (x, y) = (fit(bounds.x, left, right), fit(bounds.y, top, bottom));
    let candidates = [
        (x, bounds.bottom() + gap),
        (x, bounds.y - gap - height),
        (bounds.right() + gap, y),
        (bounds.x - gap - width, y),
    ];
    let fits = |&(x, y): &(f64, f64)| x >= left && x <= right && y >= top && y <= bottom;
    if let Some(found) = candidates.iter().copied().find(fits) {
        return found;
    }
    candidates
        .into_iter()
        .map(|(x, y)| (fit(x, left, right), fit(y, top, bottom)))
        .min_by(|a, b| {
            let covered = |&(x, y): &(f64, f64)| Rect::new(x, y, width, height).overlap(bounds);
            covered(a).total_cmp(&covered(b))
        })
        .unwrap_or((left, top))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { x: 0.0, y: 30.0, width: 1440.0, height: 870.0 };
    const SIZE: (f64, f64) = (460.0, 420.0);

    fn area(x: f64, y: f64, width: f64, height: f64) -> Area {
        let bounds = Rect::new(x, y, width, height);
        Area { bounds, end: Rect::new(x, y + height - 20.0, width, 20.0) }
    }

    fn inside(point: (f64, f64), size: (f64, f64), edge: f64) -> bool {
        point.0 >= WORK.x + edge
            && point.1 >= WORK.y + edge
            && point.0 + size.0 <= WORK.right() - edge
            && point.1 + size.1 <= WORK.bottom() - edge
    }

    #[test]
    fn 图标_在末尾下方8_放不下到上方_始终在屏幕里() {
        assert_eq!(place_icon(&area(200.0, 300.0, 100.0, 60.0), 28.0, 8.0, &WORK), (286.0, 368.0));
        let (_, y) = place_icon(&area(200.0, 820.0, 100.0, 60.0), 28.0, 8.0, &WORK);
        assert_eq!(y, 820.0 - 8.0 - 28.0, "下方空间不足，放到整个选区上方");
        let (x, _) = place_icon(&area(1380.0, 300.0, 60.0, 20.0), 28.0, 8.0, &WORK);
        assert_eq!(x, WORK.right() - 28.0);
        // 选区占满整屏高度：贴在末尾右侧，不盖住文字
        let point = place_icon(&area(100.0, 30.0, 600.0, 870.0), 28.0, 8.0, &WORK);
        assert_eq!(point, (708.0, 872.0));
        assert!(inside(point, (28.0, 28.0), 0.0));
    }

    #[test]
    fn 悬浮窗_按下上右左的顺序选位置() {
        assert_eq!(place_panel(&area(200.0, 200.0, 100.0, 20.0), SIZE, 8.0, 8.0, &WORK), (200.0, 228.0), "下方");
        assert_eq!(place_panel(&area(200.0, 600.0, 100.0, 20.0), SIZE, 8.0, 8.0, &WORK), (200.0, 172.0), "上方");
        assert_eq!(place_panel(&area(100.0, 300.0, 300.0, 300.0), SIZE, 8.0, 8.0, &WORK), (408.0, 300.0), "右侧");
        assert_eq!(place_panel(&area(1000.0, 300.0, 300.0, 300.0), SIZE, 8.0, 8.0, &WORK), (532.0, 300.0), "左侧");
    }

    #[test]
    fn 悬浮窗_离边缘至少8_选区铺满时也不出屏幕() {
        for target in [
            area(1430.0, 40.0, 10.0, 20.0),
            area(0.0, 880.0, 10.0, 20.0),
            area(0.0, 30.0, 1440.0, 870.0),
            area(-300.0, -50.0, 10.0, 10.0),
        ] {
            let point = place_panel(&target, SIZE, 8.0, 8.0, &WORK);
            assert!(inside(point, SIZE, 8.0), "{target:?} → {point:?}");
        }
    }

    #[test]
    fn 副屏在左侧_负坐标照样按那块屏摆放() {
        let left = Rect::new(-1920.0, 0.0, 1920.0, 1080.0);
        let point = place_panel(&area(-400.0, 100.0, 80.0, 20.0), SIZE, 8.0, 8.0, &left);
        assert_eq!(point, (-468.0, 128.0), "右边缘收进副屏，不跨到主屏");
    }

    #[test]
    fn 零尺寸与非有限坐标不可用() {
        assert!(!Rect::new(0.0, 1107.0, 0.0, 0.0).is_usable(), "Chrome 的占位坐标");
        assert!(!Rect::new(f64::INFINITY, 0.0, 10.0, 10.0).is_usable());
        assert!(Rect::new(-20.0, 5.0, 10.0, 12.0).is_usable());
    }
}
