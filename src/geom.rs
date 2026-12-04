//! 屏幕上的矩形和两套坐标之间的换算。纯计算。
//!
//! 窗口服务器报窗口位置用的坐标：原点在主屏左上角，y 向下。AppKit 摆窗口用的坐标：原点在主屏左下角，y 向上。
//! 两者的 x 一样，y 关于主屏的高度对称，所以同一个换算两个方向都能用。

/// 一个矩形，单位是“点”。用哪套坐标由拿着它的地方说明。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    /// 换到另一套坐标。`main_height` 是主屏（原点所在的那块屏）的高度。
    pub fn flipped(self, main_height: f64) -> Self {
        Self {
            y: main_height - self.y - self.h,
            ..self
        }
    }

    /// 两个矩形是不是在同一个位置、同样大小。窗口位置都是整点或半点，差不到半个点就算一样。
    pub fn same_as(self, other: Self) -> bool {
        const SLACK: f64 = 0.5;
        (self.x - other.x).abs() < SLACK
            && (self.y - other.y).abs() < SLACK
            && (self.w - other.w).abs() < SLACK
            && (self.h - other.h).abs() < SLACK
    }
}

impl std::fmt::Display for Rect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}@{},{}", self.w, self.h, self.x, self.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flipping_is_its_own_inverse() {
        // 主屏高 900：贴着屏幕顶的窗口，换过去 y 是 900 减它的高。
        let top = Rect::new(100.0, 0.0, 800.0, 600.0);
        assert_eq!(top.flipped(900.0), Rect::new(100.0, 300.0, 800.0, 600.0));
        assert_eq!(top.flipped(900.0).flipped(900.0), top);
        // 主屏上方的另一块屏上的窗口：一套坐标里 y 是负的，另一套里超过主屏的高。
        let above = Rect::new(0.0, -500.0, 300.0, 200.0);
        assert_eq!(above.flipped(900.0), Rect::new(0.0, 1200.0, 300.0, 200.0));
    }

    #[test]
    fn nearly_equal_rects_count_as_the_same() {
        let r = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert!(r.same_as(Rect::new(10.2, 19.8, 100.4, 50.0)));
        assert!(!r.same_as(Rect::new(11.0, 20.0, 100.0, 50.0)));
        assert!(!r.same_as(Rect::new(10.0, 20.0, 100.0, 51.0)));
    }
}
