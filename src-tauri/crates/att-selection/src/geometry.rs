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

/// 选区占的位置：`bounds` 是整个选区的外框，`end` 是末尾那一行。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub bounds: Rect,
    pub end: Rect,
}

/// 把 `value` 收进 `[low, high]`；放不下时贴着 `low`。
fn fit(value: f64, low: f64, high: f64) -> f64 {
    value.min(high).max(low)
}

/// 图标或工具栏对准松开点，纵向避开整个选区。向上跨行拖选时优先靠上。
pub fn place_icon(
    bounds: &Rect,
    release: (f64, f64),
    prefer_above: bool,
    size: (f64, f64),
    gap: f64,
    work: &Rect,
) -> (f64, f64) {
    let (width, height) = size;
    let x = fit(release.0 - width / 2.0, work.x, work.right() - width);
    let below = bounds.bottom().max(release.1) + gap;
    let above = bounds.y.min(release.1) - gap - height;
    let fits_below = below + height <= work.bottom();
    if above >= work.y && (prefer_above || !fits_below) {
        return (x, above);
    }
    if fits_below {
        return (x, below);
    }
    // 上下都放不下时靠松开点一侧，尽量让鼠标留在按钮外。
    let right = release.0 + gap;
    let beside = if right + width <= work.right() { right } else { release.0 - gap - width };
    (fit(beside, work.x, work.right() - width), fit(release.1 - height / 2.0, work.y, work.bottom() - height))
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
    fn 图标_正反拖选与双击三击都对准松开点() {
        use crate::gesture::Gesture;
        let bounds = Rect::new(100.0, 300.0, 600.0, 60.0);
        let place = |from, to, clicks| {
            let g = Gesture { from, to, clicks, shift: false };
            place_icon(&bounds, g.to, g.dragged_up(1.0), (28.0, 28.0), 8.0, &WORK)
        };
        assert_eq!(place((100.0, 310.0), (520.0, 350.0), 1), (506.0, 368.0));
        assert_eq!(place((520.0, 350.0), (100.0, 310.0), 1), (86.0, 264.0));
        assert_eq!(place((520.0, 350.0), (210.0, 347.0), 1), (196.0, 368.0));
        for clicks in [2, 3] {
            assert_eq!(place((460.0, 310.0), (460.0, 310.0), clicks), (446.0, 368.0));
        }
    }

    #[test]
    fn 图标_避开选区和屏幕边缘() {
        let place = |bounds, point, up| place_icon(&bounds, point, up, (28.0, 28.0), 8.0, &WORK);
        let bottom = Rect::new(0.0, 820.0, 100.0, 60.0);
        assert_eq!(place(bottom, (1.0, 870.0), false), (0.0, 784.0));
        let top = Rect::new(1380.0, 30.0, 60.0, 60.0);
        assert_eq!(place(top, (1439.0, 40.0), true), (1412.0, 98.0));
        assert_eq!(place(WORK, (700.0, 890.0), false), (708.0, 872.0));
        assert_eq!(place(WORK, (1430.0, 40.0), true), (1394.0, 30.0));
    }

    #[test]
    fn 工具栏_按松开点居中并收进高缩放副屏() {
        let work = Rect::new(-1920.0, 0.0, 1920.0, 1080.0);
        let bounds = Rect::new(-1000.0, 300.0, 1200.0, 40.0);
        let place = |x| place_icon(&bounds, (x, 320.0), false, (580.0, 56.0), 16.0, &work);
        assert_eq!(place(-800.0), (-1090.0, 356.0));
        assert_eq!(place(-10.0), (-580.0, 356.0));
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
