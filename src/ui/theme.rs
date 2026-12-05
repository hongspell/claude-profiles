//! 管理窗口和菜单栏面板共用的“长相”：配色、字体、带光晕的圆点和开关，以及半透明程度的设置。
//!
//! 配色是自己定的一套暖灰加陶土色，深浅两种外观各一份，不用系统的窗口色：
//! 底下垫的是系统的毛玻璃，上面这层颜色带透明度，透明度由用户在管理窗口里调。

use std::cell::Cell;
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAffineTransformNSAppKitAdditions, NSAppearanceCustomization, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSBezierPath, NSColor, NSFont, NSFontAttributeName,
    NSFontDescriptorSystemDesignSerif, NSFontWeightMedium, NSFontWeightRegular,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSGraphicsContext, NSKernAttributeName,
    NSShadow, NSStringDrawing, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSAffineTransform, NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString,
};

use crate::look::{self, Color};

/// 强调色：调色板里的第一个。还没有 profile 的时候用它。
pub const ACCENT: Color = Color::rgb(0xef, 0x97, 0x78);
/// 危险操作（删除）用的红。
pub const DANGER: Color = Color::rgb(0xf9, 0x77, 0x70);
/// “在运行”的绿。
pub const LIVE: Color = Color::rgb(0x6c, 0xd0, 0x92);
/// 告警的琥珀色。
pub const WARN: Color = Color::rgb(0xee, 0xb1, 0x54);
/// 压在浅色块上的字。
pub const INK_ON_LIGHT: Color = Color::rgb(0x12, 0x12, 0x12);

/// 动效的几个时长（秒）：一下就完的、一般的、要走一段路的。
pub const QUICK: f64 = 0.15;
pub const FAST: f64 = 0.25;
pub const MEDIUM: f64 = 0.35;
/// 按下去缩到多大。
pub const PRESSED: f64 = 0.97;

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

pub fn inset(area: NSRect, by: f64) -> NSRect {
    rect(
        area.origin.x + by,
        area.origin.y + by,
        area.size.width - 2.0 * by,
        area.size.height - 2.0 * by,
    )
}

fn hex(value: u32, alpha: f64) -> Retained<NSColor> {
    let part = |shift: u32| f64::from((value >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), alpha)
}

pub fn white(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha)
}

pub fn black(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, alpha)
}

pub fn solid(color: Color, alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(color.r) / 255.0,
        f64::from(color.g) / 255.0,
        f64::from(color.b) / 255.0,
        alpha,
    )
}

/// 往白（`toward` 为正）或往黑（为负）调一点。
pub fn shade(color: Color, toward: f64) -> Color {
    let target = if toward >= 0.0 { 255.0 } else { 0.0 };
    let amount = toward.abs().min(1.0);
    let mix = |part: u8| {
        let part = f64::from(part);
        (part + (target - part) * amount).round().clamp(0.0, 255.0) as u8
    };
    Color::rgb(mix(color.r), mix(color.g), mix(color.b))
}

/// 测试和探测用：不问系统，就当“辅助功能 > 显示”里开着这几项，逗号隔开：
/// `opaque`（降低透明度）、`contrast`（增强对比度）、`still`（减少动态效果）。
const ENV_ACCESS: &str = "CLAUDE_PROFILES_ACCESS";

/// 系统“辅助功能 > 显示”里和我们有关的三个开关。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Access {
    /// 降低透明度：表面那层颜色不透，滑块调不动。
    pub opaque: bool,
    /// 增强对比度：细线、次要的字、开关的轨道都加重。
    pub contrast: bool,
    /// 减少动态效果：不做渐变过渡，直接到位。
    pub still: bool,
}

impl Access {
    fn parse(text: &str) -> Self {
        let has = |word: &str| text.split(',').any(|part| part.trim() == word);
        Self {
            opaque: has("opaque"),
            contrast: has("contrast"),
            still: has("still"),
        }
    }

    /// 现问一遍。用户随时可能在系统设置里改，所以不记着。
    pub fn now() -> Self {
        if let Ok(text) = std::env::var(ENV_ACCESS) {
            return Self::parse(&text);
        }
        let workspace = NSWorkspace::sharedWorkspace();
        Self {
            opaque: workspace.accessibilityDisplayShouldReduceTransparency(),
            contrast: workspace.accessibilityDisplayShouldIncreaseContrast(),
            still: workspace.accessibilityDisplayShouldReduceMotion(),
        }
    }
}

/// 从 `from` 到 `to` 走了 `t`（0 到 1）这么多时的位置：先快后慢。
fn eased(from: f64, to: f64, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let left = 1.0 - t;
    from + (to - from) * (1.0 - left * left * left)
}

/// 一个会在一小段时间里滑到目标的数：悬停的光有多亮、开关的钮在哪、面板有多不透明。
/// 它自己不计时也不重画：谁用它，谁在它还在动的时候接着画。
pub struct Tween {
    from: Cell<f64>,
    to: Cell<f64>,
    since: Cell<Option<Instant>>,
    secs: f64,
}

impl Tween {
    pub fn new(value: f64, secs: f64) -> Self {
        Self {
            from: Cell::new(value),
            to: Cell::new(value),
            since: Cell::new(None),
            secs,
        }
    }

    /// 换一个目标。`still` 时直接到位。目标没变就什么都不做，返回假。
    pub fn aim(&self, to: f64, still: bool) -> bool {
        if self.to.get() == to {
            return false;
        }
        self.from.set(if still { to } else { self.value() });
        self.to.set(to);
        self.since.set(Some(Instant::now()));
        true
    }

    /// 不过渡，直接定在这个数上。
    pub fn snap(&self, to: f64) {
        self.from.set(to);
        self.to.set(to);
        self.since.set(None);
    }

    pub fn target(&self) -> f64 {
        self.to.get()
    }

    fn progress(&self) -> f64 {
        match self.since.get() {
            Some(at) if self.secs > 0.0 => (at.elapsed().as_secs_f64() / self.secs).min(1.0),
            _ => 1.0,
        }
    }

    pub fn value(&self) -> f64 {
        eased(self.from.get(), self.to.get(), self.progress())
    }

    pub fn moving(&self) -> bool {
        self.from.get() != self.to.get() && self.progress() < 1.0
    }
}

/// 一次性的脉冲：点了一下之后，从 0 走到 1 就结束（一道扫过去的光、边上亮一下）。
/// 和 [`Tween`] 一样，它自己不计时也不重画。
pub struct Pulse {
    since: Cell<Option<Instant>>,
    /// 探测用：钉在某个进度上不动。
    pinned: Cell<Option<f64>>,
    secs: f64,
}

impl Pulse {
    pub fn new(secs: f64) -> Self {
        Self {
            since: Cell::new(None),
            pinned: Cell::new(None),
            secs,
        }
    }

    /// 从头来一次。
    pub fn start(&self) {
        self.since.set(Some(Instant::now()));
    }

    /// 钉在这个进度上（`None` 是放开，回到没在走的样子）。
    pub fn pin(&self, at: Option<f64>) {
        self.pinned.set(at);
        self.since.set(None);
    }

    /// 走到哪了，0 到 1；没在走就是 `None`。
    pub fn progress(&self) -> Option<f64> {
        if let Some(at) = self.pinned.get() {
            return Some(at.clamp(0.0, 1.0));
        }
        let at = self.since.get()?;
        let gone = at.elapsed().as_secs_f64() / self.secs;
        if gone < 1.0 {
            Some(gone)
        } else {
            self.since.set(None);
            None
        }
    }

    pub fn active(&self) -> bool {
        self.pinned.get().is_none() && self.progress().is_some()
    }
}

/// 冲过头一点再回来的曲线：`t` 从 0 到 1，结果从 0 到 1，中途会略微超过 1。
pub fn overshoot(t: f64) -> f64 {
    const BACK: f64 = 1.70158;
    let t = t.clamp(0.0, 1.0) - 1.0;
    1.0 + (BACK + 1.0) * t * t * t + BACK * t * t
}

/// 以 `area` 的中心为准放大或缩小着去画（按下去的按钮整个小一点）。
pub fn scaled(area: NSRect, scale: f64, draw: impl FnOnce()) {
    if (scale - 1.0).abs() < 0.0005 {
        draw();
        return;
    }
    let context = NSGraphicsContext::currentContext();
    if let Some(context) = &context {
        context.saveGraphicsState();
    }
    let x = area.origin.x + area.size.width / 2.0;
    let y = area.origin.y + area.size.height / 2.0;
    let turn = NSAffineTransform::transform();
    turn.translateXBy_yBy(x, y);
    turn.scaleBy(scale);
    turn.translateXBy_yBy(-x, -y);
    turn.concat();
    draw();
    if let Some(context) = &context {
        context.restoreGraphicsState();
    }
}

/// 带着一道往下落的浅影子去画：东西像是浮在面上一点点。`drop` 是影子往下偏多少。
pub fn with_shadow(alpha: f64, blur: f64, drop: f64, draw: impl FnOnce()) {
    let context = NSGraphicsContext::currentContext();
    if let Some(context) = &context {
        context.saveGraphicsState();
    }
    if alpha > 0.0 {
        let shadow = NSShadow::new();
        shadow.setShadowColor(Some(&black(alpha)));
        shadow.setShadowBlurRadius(blur);
        shadow.setShadowOffset(NSSize::new(0.0, -drop));
        shadow.set();
    }
    draw();
    if let Some(context) = &context {
        context.restoreGraphicsState();
    }
}

/// 太长的字中间用省略号代替。
pub fn middle(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit || limit < 5 {
        return text.to_owned();
    }
    let head = (limit - 1) / 2;
    let tail = limit - 1 - head;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

/// 现在是深色外观还是浅色外观、要不要加重对比。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub contrast: bool,
}

impl Theme {
    /// 按这个视图现在实际用的外观来。
    pub fn of(view: &NSView) -> Self {
        // SAFETY: AppKit 导出的两个常量字符串，进程存续期间一直有效。
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let best = view
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[light, dark]));
        let access = Access::now();
        Self {
            dark: best.is_some_and(|name| name.isEqualToString(dark)),
            contrast: access.contrast,
        }
    }

    /// 垫在东西底下的一层淡淡的白（深色外观）或黑（浅色外观）。
    fn wash(&self, dark: f64, light: f64) -> Retained<NSColor> {
        if self.dark { white(dark) } else { black(light) }
    }

    /// 窗口主体的底色。不带一点色相的灰，不透。
    pub fn surface(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x141414, 1.0)
        } else {
            hex(0xfafafa, 1.0)
        }
    }

    /// 侧栏的底色，比主体沉一点。
    pub fn sidebar(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x111111, 1.0)
        } else {
            hex(0xf2f2f2, 1.0)
        }
    }

    /// 卡片的底色，比主体高一级。
    pub fn card(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x1a1a1a, 1.0)
        } else {
            hex(0xffffff, 1.0)
        }
    }

    /// 弹出来的面板的底色，再高一级。
    pub fn raised(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x222222, 1.0)
        } else {
            hex(0xffffff, 1.0)
        }
    }

    /// 嵌进去的一小块（预览图）的底色，比主体还沉。
    pub fn well(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x0c0c0c, 1.0)
        } else {
            hex(0xececec, 1.0)
        }
    }

    pub fn text(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0xf5f5f5, 1.0)
        } else {
            hex(0x171717, 1.0)
        }
    }

    /// 和 [`Theme::text`] 反着的颜色：压在用文字颜色涂的块上的字。
    pub fn inverse(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x121212, 1.0)
        } else {
            hex(0xfafafa, 1.0)
        }
    }

    pub fn secondary(&self) -> Retained<NSColor> {
        match (self.dark, self.contrast) {
            (true, false) => hex(0xa1a1a1, 1.0),
            (true, true) => hex(0xdcdcdc, 1.0),
            (false, false) => hex(0x5f5f5f, 1.0),
            (false, true) => hex(0x333333, 1.0),
        }
    }

    pub fn tertiary(&self) -> Retained<NSColor> {
        match (self.dark, self.contrast) {
            (true, false) => hex(0x6e6e6e, 1.0),
            (true, true) => hex(0xa1a1a1, 1.0),
            (false, false) => hex(0x8f8f8f, 1.0),
            (false, true) => hex(0x5f5f5f, 1.0),
        }
    }

    /// 一个带语义的颜色（在运行、告警、危险）当字用时的样子：浅色外观里压暗，不然看不清。
    pub fn tone(&self, color: Color) -> Retained<NSColor> {
        solid(
            if self.dark {
                color
            } else {
                shade(color, -0.38)
            },
            1.0,
        )
    }

    /// 细线和卡片的描边。
    pub fn hairline(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.42, 0.42)
        } else {
            self.wash(0.09, 0.09)
        }
    }

    /// 重一点的描边：弹出面板、键帽。
    pub fn edge(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.5, 0.5)
        } else {
            self.wash(0.16, 0.14)
        }
    }

    /// 选中的行、鼠标停着的灰按钮垫的那层。
    pub fn selected(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.22, 0.16)
        } else {
            self.wash(0.11, 0.08)
        }
    }

    /// 不强调的按钮垫的那层。
    pub fn control(&self) -> Retained<NSColor> {
        self.wash(0.06, 0.05)
    }

    /// 鼠标停着的行垫的那层。`level` 是 0 到 1：渐渐亮起来的过程。
    pub fn hover(&self, level: f64) -> Retained<NSColor> {
        self.wash(0.06 * level, 0.05 * level)
    }

    /// 关着的开关的轨道、没亮的刻度。
    pub fn track(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.40, 0.40)
        } else {
            self.wash(0.11, 0.10)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
}

impl Weight {
    fn value(self) -> f64 {
        // SAFETY: AppKit 导出的常量，只是几个数。
        unsafe {
            match self {
                Self::Regular => NSFontWeightRegular,
                Self::Medium => NSFontWeightMedium,
                Self::Semibold => NSFontWeightSemibold,
            }
        }
    }
}

/// 字体。`serif` 是系统的衬线体（New York），只用在大标题上。
pub fn font(size: f64, weight: Weight, serif: bool) -> Retained<NSFont> {
    let plain = NSFont::systemFontOfSize_weight(size, weight.value());
    if !serif {
        return plain;
    }
    // SAFETY: AppKit 导出的常量字符串，进程存续期间一直有效。
    let design = unsafe { NSFontDescriptorSystemDesignSerif };
    plain
        .fontDescriptor()
        .fontDescriptorWithDesign(design)
        .and_then(|descriptor| NSFont::fontWithDescriptor_size(&descriptor, size))
        .unwrap_or(plain)
}

/// 等宽字体：版本号、路径、进程号、键帽上的字。
pub fn mono(size: f64, weight: Weight) -> Retained<NSFont> {
    NSFont::monospacedSystemFontOfSize_weight(size, weight.value())
}

/// 数字等宽的系统字体：会跳动的数（用量的百分数）用它，数在变的时候宽度不抖。
pub fn digits(size: f64, weight: Weight) -> Retained<NSFont> {
    NSFont::monospacedDigitSystemFontOfSize_weight(size, weight.value())
}

fn attributes(font: &NSFont, color: &NSColor) -> Retained<NSDictionary<NSString, AnyObject>> {
    let font: &AnyObject = font;
    let color: &AnyObject = color;
    // SAFETY: AppKit 导出的两个常量字符串，进程存续期间一直有效。
    let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
    NSDictionary::from_slices(&keys, &[font, color])
}

pub fn measure(text: &str, font: &NSFont) -> NSSize {
    let attributes = attributes(font, &NSColor::blackColor());
    // SAFETY: 属性字典里的键和值的类型是这个方法要的（字体、颜色）。
    unsafe { NSString::from_str(text).sizeWithAttributes(Some(&attributes)) }
}

/// 在 `(x, y)` 写一行字。只在画图的时候调（要有当前的绘图上下文）。
pub fn write(text: &str, x: f64, y: f64, font: &NSFont, color: &NSColor) {
    let attributes = attributes(font, color);
    // SAFETY: 属性字典里的键和值的类型是这个方法要的；调用方正在画图，有当前的绘图上下文。
    unsafe {
        NSString::from_str(text).drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attributes));
    }
}

/// 和 [`write`] 一样，只是字与字之间收紧（`kern` 为负）或放宽一点：大号的标题和数字要收紧才好看。
pub fn write_tracked(text: &str, x: f64, y: f64, font: &NSFont, color: &NSColor, kern: f64) {
    let font: &AnyObject = font;
    let color: &AnyObject = color;
    let kern = NSNumber::new_f64(kern);
    let spacing: &AnyObject = &kern;
    // SAFETY: AppKit 导出的三个常量字符串，进程存续期间一直有效。
    let keys = unsafe {
        [
            NSFontAttributeName,
            NSForegroundColorAttributeName,
            NSKernAttributeName,
        ]
    };
    let attributes = NSDictionary::from_slices(&keys, &[font, color, spacing]);
    // SAFETY: 属性字典里的键和值的类型是这个方法要的（字体、颜色、一个数）；调用方正在画图。
    unsafe {
        NSString::from_str(text).drawAtPoint_withAttributes(NSPoint::new(x, y), Some(&attributes));
    }
}

/// 圆角矩形的路径。
pub fn rounded(area: NSRect, radius: f64) -> Retained<NSBezierPath> {
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius)
}

/// 标志：左右错开的两个半圆。`area` 是它占的正方形（四周自带留白），`flipped` 是所在的视图原点在不在左上角。
/// 左半个圆心偏上，右半个偏下；两半之间留一道缝。
pub fn mark(area: NSRect, left: &NSColor, right: &NSColor, flipped: bool) {
    let unit = area.size.width / 160.0;
    let half = |cx: f64, cy: f64, from: f64| {
        let cy = if flipped { cy } else { 160.0 - cy };
        let center = NSPoint::new(area.origin.x + cx * unit, area.origin.y + cy * unit);
        let path = NSBezierPath::bezierPath();
        // 从正上（或正下）绕半圈：90° 到 270° 经过正左，270° 到 450° 经过正右，原点在哪个角都一样。
        path.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(
            center,
            52.0 * unit,
            from,
            from + 180.0,
        );
        path.closePath();
        path
    };
    left.setFill();
    half(74.0, 74.0, 90.0).fill();
    right.setFill();
    half(86.0, 86.0, 270.0).fill();
}

/// 在 `area` 里横竖都居中写一行字。
pub fn write_centered(text: &str, area: NSRect, font: &NSFont, color: &NSColor) {
    let size = measure(text, font);
    write(
        text,
        area.origin.x + (area.size.width - size.width) / 2.0,
        area.origin.y + (area.size.height - size.height) / 2.0,
        font,
        color,
    );
}

/// 一颗四角星：中心在 `(cx, cy)`，尖到中心的距离是 `reach`。
fn sparkle(cx: f64, cy: f64, reach: f64) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPath();
    let tips = [(0.0, -1.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)];
    path.moveToPoint(NSPoint::new(cx, cy - reach));
    for index in 0..tips.len() {
        let (fx, fy) = tips[index];
        let (tx, ty) = tips[(index + 1) % tips.len()];
        // 两个尖之间往里凹：控制点离中心很近。
        let pinch = 0.14 * reach;
        path.curveToPoint_controlPoint(
            NSPoint::new(cx + tx * reach, cy + ty * reach),
            NSPoint::new(cx + (fx + tx) * pinch, cy + (fy + ty) * pinch),
        );
    }
    path.closePath();
    path
}

/// 一个 profile 的头像：一个正圆，平涂它的颜色；中间是名字里第一个英文字母或数字，
/// 名字里没有的话是两颗星。管理窗口、菜单栏面板、菜单栏图标用的都是它，所以认得出是同一样东西。
pub fn avatar(area: NSRect, color: Color, name: &str, flipped: bool) {
    let side = area.size.width;
    solid(color, 1.0).setFill();
    NSBezierPath::bezierPathWithOvalInRect(area).fill();

    let ink = if color.is_light() {
        solid(INK_ON_LIGHT, 1.0)
    } else {
        white(0.97)
    };
    let letter = look::letter(name);
    if !letter.is_empty() {
        write_centered(
            &letter,
            area,
            &font(side * 0.46, Weight::Semibold, false),
            &ink,
        );
        return;
    }
    // 没有字母可写：一大一小两颗星，小的在右上。
    let up = if flipped { -1.0 } else { 1.0 };
    let (cx, cy) = (area.origin.x + side / 2.0, area.origin.y + side / 2.0);
    ink.setFill();
    sparkle(cx - side * 0.05, cy - up * side * 0.05, side * 0.24).fill();
    sparkle(cx + side * 0.19, cy + up * side * 0.19, side * 0.10).fill();
}

/// 菜单栏上的徽标：一颗这个 profile 颜色的小胶囊，里面是名字的首字母（没有字母就是一颗星）。
pub fn badge(area: NSRect, color: Color, name: &str) {
    let radius = area.size.height / 2.0;
    solid(color, 1.0).setFill();
    rounded(area, radius).fill();
    let ink = if color.is_light() {
        solid(INK_ON_LIGHT, 1.0)
    } else {
        white(0.97)
    };
    let letter = look::letter(name);
    if letter.is_empty() {
        ink.setFill();
        sparkle(
            area.origin.x + area.size.width / 2.0,
            area.origin.y + radius,
            radius * 0.62,
        )
        .fill();
    } else {
        let font = font(area.size.height * 0.72, Weight::Semibold, false);
        write_centered(&letter, area, &font, &ink);
    }
}

/// 开关的钮在半路上最多被拉长多少。
const STRETCH: f64 = 4.0;

/// 一个开关。`level` 是 0（关）到 1（开）：钮滑过去、轨道渐渐变成“开着”的样子的过程。
/// `area` 是轨道的范围。开着不上颜色：轨道变成文字的颜色，钮变成底的颜色。
pub fn switch(area: NSRect, level: f64, theme: &Theme, enabled: bool) {
    let level = level.clamp(0.0, 1.0);
    let dim = if enabled { 1.0 } else { 0.45 };
    let radius = area.size.height / 2.0;
    let track = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius);
    theme.track().setFill();
    track.fill();
    if level > 0.0 {
        theme.text().colorWithAlphaComponent(level * dim).setFill();
        track.fill();
    }
    if theme.contrast {
        let rim = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            inset(area, 0.5),
            radius,
            radius,
        );
        rim.setLineWidth(1.0);
        theme.secondary().setStroke();
        rim.stroke();
    }
    // 钮在半路上被拉长一点（两头是圆的），到位了收回成正圆：像是被拖过去的。
    let size = area.size.height - 4.0;
    let long = size + STRETCH * 4.0 * level * (1.0 - level);
    let travel = area.size.width - long - 4.0;
    let x = area.origin.x + 2.0 + travel * level;
    let knob = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        rect(x, area.origin.y + 2.0, long, size),
        size / 2.0,
        size / 2.0,
    );
    theme
        .secondary()
        .colorWithAlphaComponent((1.0 - level) * dim)
        .setFill();
    knob.fill();
    theme.inverse().colorWithAlphaComponent(level).setFill();
    knob.fill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_access_switches_are_read_from_a_list() {
        assert_eq!(Access::parse(""), Access::default());
        let all = Access::parse("opaque, contrast,still");
        assert!(all.opaque && all.contrast && all.still);
        let one = Access::parse("still");
        assert!(one.still && !one.opaque && !one.contrast);
    }

    #[test]
    fn easing_starts_fast_and_lands_exactly() {
        assert_eq!(eased(0.0, 1.0, 0.0), 0.0);
        assert_eq!(eased(0.0, 1.0, 1.0), 1.0);
        assert_eq!(eased(2.0, 4.0, 7.0), 4.0);
        // 走了一半的时间，已经过了大半的路。
        assert!(eased(0.0, 1.0, 0.5) > 0.8);
        assert!(eased(1.0, 0.0, 0.5) < 0.2);
    }

    #[test]
    fn a_tween_jumps_when_told_to_stay_still() {
        let tween = Tween::new(0.0, 10.0);
        assert!(!tween.aim(0.0, false));
        assert!(tween.aim(1.0, true));
        assert_eq!(tween.value(), 1.0);
        assert!(!tween.moving());
        // 不跳的话，刚开始还在路上。
        assert!(tween.aim(0.0, false));
        assert!(tween.moving());
        assert!(tween.value() > 0.5);
        assert_eq!(tween.target(), 0.0);
        tween.snap(0.3);
        assert_eq!(tween.value(), 0.3);
        assert!(!tween.moving());
    }

    #[test]
    fn a_pulse_runs_once_and_can_be_pinned() {
        let pulse = Pulse::new(10.0);
        assert_eq!(pulse.progress(), None);
        assert!(!pulse.active());
        pulse.start();
        assert!(pulse.active());
        assert!(pulse.progress().is_some_and(|at| at < 0.5));
        pulse.pin(Some(0.4));
        assert_eq!(pulse.progress(), Some(0.4));
        assert!(!pulse.active());
        pulse.pin(None);
        assert_eq!(pulse.progress(), None);
        // 时间到了就自己停。
        let short = Pulse::new(0.0);
        short.start();
        assert_eq!(short.progress(), None);
    }

    #[test]
    fn overshooting_passes_one_and_comes_back() {
        assert!(overshoot(0.0).abs() < 1e-9);
        assert!((overshoot(1.0) - 1.0).abs() < 1e-9);
        assert!(overshoot(0.7) > 1.0);
    }

    #[test]
    fn long_text_loses_its_middle() {
        assert_eq!(middle("short", 10), "short");
        assert_eq!(middle("abcdefghijkl", 7), "abc…jkl");
        assert_eq!(middle("一二三四五六七八九十", 6).chars().count(), 6);
    }

    #[test]
    fn shading_moves_toward_white_or_black() {
        let base = Color::rgb(100, 100, 100);
        assert_eq!(shade(base, 0.0), base);
        assert_eq!(shade(base, 1.0), Color::rgb(255, 255, 255));
        assert_eq!(shade(base, -1.0), Color::rgb(0, 0, 0));
        assert!(shade(base, 0.2).r > base.r && shade(base, -0.2).r < base.r);
    }
}
