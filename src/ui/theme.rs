//! 管理窗口和菜单栏面板共用的“长相”：配色、字体、带光晕的圆点和开关，以及半透明程度的设置。
//!
//! 配色是自己定的一套暖灰加陶土色，深浅两种外观各一份，不用系统的窗口色：
//! 底下垫的是系统的毛玻璃，上面这层颜色带透明度，透明度由用户在管理窗口里调。

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::Instant;

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAffineTransformNSAppKitAdditions, NSAppearanceCustomization, NSAppearanceNameAqua,
    NSAppearanceNameDarkAqua, NSBezierPath, NSColor, NSFont, NSFontAttributeName,
    NSFontDescriptorSystemDesignRounded, NSFontDescriptorSystemDesignSerif, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSGradient,
    NSGraphicsContext, NSShadow, NSStringDrawing, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSAffineTransform, NSArray, NSDictionary, NSPoint, NSRect, NSSize, NSString,
};

use objc2_app_kit::{NSGradientDrawingOptions, NSWindingRule};

use crate::look::{self, Color};

/// 强调色：陶土色。
pub const ACCENT: Color = Color::rgb(0xd9, 0x77, 0x57);
/// 危险操作（删除）用的红。
pub const DANGER: Color = Color::rgb(0xe5, 0x5b, 0x4d);
/// “在运行”的绿。
pub const LIVE: Color = Color::rgb(0x5f, 0xc9, 0x8a);
/// 告警的琥珀色。
pub const WARN: Color = Color::rgb(0xe0, 0xa9, 0x4a);

pub const MIN_OPACITY: f64 = 0.45;
pub const MAX_OPACITY: f64 = 1.0;
pub const DEFAULT_OPACITY: f64 = 0.86;
const PREFS: &str = "manager.prefs";
const OPACITY_KEY: &str = "opacity";

/// 半透明程度记在哪个文件里。
pub fn prefs_path(root: &Path) -> PathBuf {
    root.join(PREFS)
}

fn parse_opacity(text: &str) -> Option<f64> {
    let value: f64 = text
        .lines()
        .find_map(|line| line.strip_prefix(OPACITY_KEY)?.strip_prefix('='))?
        .trim()
        .parse()
        .ok()?;
    value
        .is_finite()
        .then(|| value.clamp(MIN_OPACITY, MAX_OPACITY))
}

/// 读半透明程度。没设过、读不了、写得不对，都用默认的。
pub fn load_opacity(root: &Path) -> f64 {
    std::fs::read_to_string(prefs_path(root))
        .ok()
        .and_then(|text| parse_opacity(&text))
        .unwrap_or(DEFAULT_OPACITY)
}

pub fn save_opacity(root: &Path, opacity: f64) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    std::fs::write(
        prefs_path(root),
        format!(
            "{OPACITY_KEY}={:.2}\n",
            opacity.clamp(MIN_OPACITY, MAX_OPACITY)
        ),
    )
}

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

/// 一小团柔光：`center` 最亮，往外到 `reach` 褪没。只落在 `clip` 以内。
pub fn spot(clip: &NSBezierPath, center: NSPoint, reach: f64, color: Color, alpha: f64) {
    if alpha <= 0.0 || reach <= 0.0 {
        return;
    }
    let Some(gradient) = NSGradient::initWithStartingColor_endingColor(
        NSGradient::alloc(),
        &solid(color, alpha.min(1.0)),
        &solid(color, 0.0),
    ) else {
        return;
    };
    let context = NSGraphicsContext::currentContext();
    if let Some(context) = &context {
        context.saveGraphicsState();
    }
    clip.addClip();
    gradient.drawFromCenter_radius_toCenter_radius_options(
        center,
        0.0,
        center,
        reach,
        NSGradientDrawingOptions(0),
    );
    if let Some(context) = &context {
        context.restoreGraphicsState();
    }
}

/// 圆角矩形贴边的那一圈（宽 `width`）。拿它当 [`spot`] 的范围，光就只照在边上。
pub fn ring(area: NSRect, radius: f64, width: f64) -> Retained<NSBezierPath> {
    let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius);
    let inner = (radius - width).max(0.0);
    path.appendBezierPath(&NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
        inset(area, width),
        inner,
        inner,
    ));
    path.setWindingRule(NSWindingRule::EvenOdd);
    path
}

/// 沿着矩形的边走：从 `(x, y)` 那个角出发，先走横边，走了 `s` 远的地方。走过一圈就接着绕。
pub fn along(area: NSRect, s: f64) -> NSPoint {
    let (x, y) = (area.origin.x, area.origin.y);
    let (w, h) = (area.size.width, area.size.height);
    let total = 2.0 * (w + h);
    if total <= 0.0 {
        return NSPoint::new(x, y);
    }
    let s = s.rem_euclid(total);
    if s < w {
        NSPoint::new(x + s, y)
    } else if s < w + h {
        NSPoint::new(x + w, y + (s - w))
    } else if s < 2.0 * w + h {
        NSPoint::new(x + w - (s - w - h), y + h)
    } else {
        NSPoint::new(x, y + h - (s - 2.0 * w - h))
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

/// 现在是深色外观还是浅色外观、表面那层颜色有多不透明、要不要加重对比。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub opacity: f64,
    pub contrast: bool,
}

impl Theme {
    /// 按这个视图现在实际用的外观来。
    pub fn of(view: &NSView, opacity: f64) -> Self {
        // SAFETY: AppKit 导出的两个常量字符串，进程存续期间一直有效。
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let best = view
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[light, dark]));
        let access = Access::now();
        Self {
            dark: best.is_some_and(|name| name.isEqualToString(dark)),
            // 系统要求降低透明度（或者加重对比）的时候，不管用户调的是多少，都不透。
            opacity: if access.opaque || access.contrast {
                1.0
            } else {
                opacity
            },
            contrast: access.contrast,
        }
    }

    /// 垫在东西底下的一层淡淡的白（深色外观）或黑（浅色外观）。
    fn wash(&self, dark: f64, light: f64) -> Retained<NSColor> {
        if self.dark { white(dark) } else { black(light) }
    }

    /// 窗口主体的底色。
    pub fn surface(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x1f1e1d, self.opacity)
        } else {
            hex(0xfaf9f5, self.opacity)
        }
    }

    /// 侧栏的底色，比主体沉一点、透一点。
    pub fn sidebar(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x141312, self.opacity * 0.82)
        } else {
            hex(0xebe8dd, self.opacity * 0.82)
        }
    }

    pub fn text(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0xf5f4ef, 1.0)
        } else {
            hex(0x1f1e1d, 1.0)
        }
    }

    pub fn secondary(&self) -> Retained<NSColor> {
        match (self.dark, self.contrast) {
            (true, false) => hex(0xb3b0a6, 1.0),
            (true, true) => hex(0xe2e0d8, 1.0),
            (false, false) => hex(0x5e5c55, 1.0),
            (false, true) => hex(0x33312d, 1.0),
        }
    }

    pub fn tertiary(&self) -> Retained<NSColor> {
        match (self.dark, self.contrast) {
            (true, false) => hex(0x7d7a72, 1.0),
            (true, true) => hex(0xb3b0a6, 1.0),
            (false, false) => hex(0x9a978e, 1.0),
            (false, true) => hex(0x5e5c55, 1.0),
        }
    }

    pub fn hairline(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.42, 0.42)
        } else {
            self.wash(0.09, 0.09)
        }
    }

    /// 选中的行、按下的按钮垫的那层。
    pub fn selected(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.22, 0.16)
        } else {
            self.wash(0.10, 0.07)
        }
    }

    /// 不强调的按钮垫的那层。
    pub fn control(&self) -> Retained<NSColor> {
        self.wash(0.07, 0.045)
    }

    /// 鼠标停着的行垫的那层。`level` 是 0 到 1：光渐渐亮起来的过程。
    pub fn hover(&self, level: f64) -> Retained<NSColor> {
        self.wash(0.07 * level, 0.045 * level)
    }

    /// 关着的开关的轨道。
    pub fn track(&self) -> Retained<NSColor> {
        if self.contrast {
            self.wash(0.40, 0.40)
        } else {
            self.wash(0.16, 0.16)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
}

/// 字体。`serif` 是系统的衬线体（New York），只用在大标题上。
pub fn font(size: f64, weight: Weight, serif: bool) -> Retained<NSFont> {
    // SAFETY: AppKit 导出的常量，只是几个数。
    let weight = unsafe {
        match weight {
            Weight::Regular => NSFontWeightRegular,
            Weight::Medium => NSFontWeightMedium,
            Weight::Semibold => NSFontWeightSemibold,
        }
    };
    let plain = NSFont::systemFontOfSize_weight(size, weight);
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

/// 带着一圈光晕去画：`draw` 里画出来的形状周围会有 `color` 的柔光。
pub fn with_glow(color: Color, alpha: f64, blur: f64, draw: impl FnOnce()) {
    let context = NSGraphicsContext::currentContext();
    if let Some(context) = &context {
        context.saveGraphicsState();
    }
    if alpha > 0.0 {
        let glow = NSShadow::new();
        glow.setShadowColor(Some(&solid(color, alpha)));
        glow.setShadowBlurRadius(blur);
        glow.setShadowOffset(NSSize::new(0.0, 0.0));
        glow.set();
    }
    draw();
    if let Some(context) = &context {
        context.restoreGraphicsState();
    }
}

/// 从上到下由亮到暗地填一个形状。`flipped` 说的是正在画的视图是不是 y 往下长。
pub fn fill_gradient(path: &NSBezierPath, color: Color, flipped: bool) {
    fill_gradient_at(path, color, 1.0, flipped);
}

/// 同上，整体带一个透明度。
pub fn fill_gradient_at(path: &NSBezierPath, color: Color, alpha: f64, flipped: bool) {
    let top = solid(shade(color, 0.20), alpha);
    let bottom = solid(shade(color, -0.10), alpha);
    match NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &top, &bottom) {
        Some(gradient) => gradient.drawInBezierPath_angle(path, if flipped { 90.0 } else { -90.0 }),
        None => {
            solid(color, alpha).setFill();
            path.fill();
        }
    }
}

/// 一个 profile 的圆点：渐变、一圈柔光、上沿一道高光，中间是名字里第一个英文字母或数字（没有就空着）。
pub fn orb(area: NSRect, color: Color, name: &str, glow: f64, flipped: bool) {
    let path = NSBezierPath::bezierPathWithOvalInRect(area);
    with_glow(color, glow, area.size.width * 0.32, || {
        solid(color, 1.0).setFill();
        path.fill();
    });
    fill_gradient(&path, color, flipped);
    let rim = NSBezierPath::bezierPathWithOvalInRect(inset(area, 0.5));
    rim.setLineWidth(1.0);
    white(0.22).setStroke();
    rim.stroke();
    let letter = look::letter(name);
    if letter.is_empty() {
        return;
    }
    let ink = if color.is_light() {
        black(0.82)
    } else {
        white(0.96)
    };
    write_centered(
        &letter,
        area,
        &font(area.size.width * 0.5, Weight::Semibold, false),
        &ink,
    );
}

/// 圆头的系统字体（SF Rounded），头像里的那个字母用。
fn rounded_font(size: f64) -> Retained<NSFont> {
    let plain = font(size, Weight::Semibold, false);
    // SAFETY: AppKit 导出的常量字符串，进程存续期间一直有效。
    let design = unsafe { NSFontDescriptorSystemDesignRounded };
    plain
        .fontDescriptor()
        .fontDescriptorWithDesign(design)
        .and_then(|descriptor| NSFont::fontWithDescriptor_size(&descriptor, size))
        .unwrap_or(plain)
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

/// 一个 profile 的头像：圆角方块（和 macOS 的应用图标一个路数），上亮下暗的渐变、顶上一层淡淡的高光、
/// 一道细边、一圈柔光；中间是名字里第一个英文字母或数字，名字里没有的话是两颗星。
/// 管理窗口、菜单栏面板、菜单栏图标用的都是它，所以认得出是同一样东西。
pub fn avatar(area: NSRect, color: Color, name: &str, flipped: bool) {
    let side = area.size.width;
    let radius = side * 0.27;
    // 平的一块颜色：不渐变、不描边、不发光。
    solid(color, 1.0).setFill();
    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius).fill();

    let ink = if color.is_light() {
        black(0.78)
    } else {
        white(0.97)
    };
    let letter = look::letter(name);
    if !letter.is_empty() {
        write_centered(&letter, area, &rounded_font(side * 0.52), &ink);
        return;
    }
    // 没有字母可写：一大一小两颗星，小的在右上。
    let up = if flipped { -1.0 } else { 1.0 };
    let (cx, cy) = (area.origin.x + side / 2.0, area.origin.y + side / 2.0);
    ink.setFill();
    sparkle(cx - side * 0.06, cy - up * side * 0.06, side * 0.27).fill();
    sparkle(cx + side * 0.21, cy + up * side * 0.21, side * 0.11).fill();
}

/// 开关的钮在半路上最多被拉长多少。
const STRETCH: f64 = 5.0;

/// 一个开关。`level` 是 0（关）到 1（开）：钮滑过去、轨道渐渐变成“开着”的样子的过程。
/// `area` 是轨道的范围。
pub fn switch(area: NSRect, level: f64, theme: &Theme, enabled: bool) {
    let level = level.clamp(0.0, 1.0);
    let radius = area.size.height / 2.0;
    let track = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius);
    theme.track().setFill();
    track.fill();
    // 开着不上颜色：深色外观里轨道变亮、钮变暗，浅色外观里轨道变暗、钮还是白的。
    let dim = if enabled { 1.0 } else { 0.5 };
    if level > 0.0 {
        if theme.dark {
            white(0.86 * level * dim).setFill();
        } else {
            black(0.80 * level * dim).setFill();
        }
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
    let shade = if theme.dark { 1.0 - 0.86 * level } else { 1.0 };
    with_glow(Color::rgb(0, 0, 0), 0.30, 2.5, || {
        NSColor::colorWithSRGBRed_green_blue_alpha(
            shade,
            shade,
            shade,
            if enabled { 1.0 } else { 0.6 },
        )
        .setFill();
        knob.fill();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_is_read_back_and_kept_in_range() {
        assert_eq!(parse_opacity("opacity=0.70\n"), Some(0.70));
        assert_eq!(parse_opacity("other=1\nopacity= 0.9 \n"), Some(0.9));
        assert_eq!(parse_opacity("opacity=0.01\n"), Some(MIN_OPACITY));
        assert_eq!(parse_opacity("opacity=7\n"), Some(MAX_OPACITY));
        assert_eq!(parse_opacity("opacity=nan\n"), None);
        assert_eq!(parse_opacity("opacity=abc\n"), None);
        assert_eq!(parse_opacity(""), None);
    }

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
    fn walking_along_a_rectangle_goes_round_and_wraps() {
        let area = rect(10.0, 20.0, 100.0, 40.0);
        let at = |s: f64| {
            let point = along(area, s);
            (point.x, point.y)
        };
        assert_eq!(at(0.0), (10.0, 20.0));
        assert_eq!(at(30.0), (40.0, 20.0));
        assert_eq!(at(110.0), (110.0, 30.0));
        assert_eq!(at(160.0), (90.0, 60.0));
        assert_eq!(at(260.0), (10.0, 40.0));
        // 一圈是 280：再走就接着绕，往回走也一样。
        assert_eq!(at(310.0), at(30.0));
        assert_eq!(at(-20.0), at(260.0));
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
