//! 管理窗口和菜单栏面板共用的“长相”：配色、字体、带光晕的圆点和开关，以及半透明程度的设置。
//!
//! 配色是自己定的一套暖灰加陶土色，深浅两种外观各一份，不用系统的窗口色：
//! 底下垫的是系统的毛玻璃，上面这层颜色带透明度，透明度由用户在管理窗口里调。

use std::path::{Path, PathBuf};

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSBezierPath,
    NSColor, NSFont, NSFontAttributeName, NSFontDescriptorSystemDesignSerif, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSGradient,
    NSGraphicsContext, NSShadow, NSStringDrawing, NSView,
};
use objc2_foundation::{NSArray, NSDictionary, NSPoint, NSRect, NSSize, NSString};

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

fn white(alpha: f64) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha)
}

fn black(alpha: f64) -> Retained<NSColor> {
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

/// 现在是深色外观还是浅色外观，以及表面那层颜色有多不透明。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub dark: bool,
    pub opacity: f64,
}

impl Theme {
    /// 按这个视图现在实际用的外观来。
    pub fn of(view: &NSView, opacity: f64) -> Self {
        // SAFETY: AppKit 导出的两个常量字符串，进程存续期间一直有效。
        let (light, dark) = unsafe { (NSAppearanceNameAqua, NSAppearanceNameDarkAqua) };
        let best = view
            .effectiveAppearance()
            .bestMatchFromAppearancesWithNames(&NSArray::from_slice(&[light, dark]));
        Self {
            dark: best.is_some_and(|name| name.isEqualToString(dark)),
            opacity,
        }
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

    /// 卡片（一组设置垫的那块底）。
    pub fn card(&self) -> Retained<NSColor> {
        if self.dark { white(0.055) } else { white(0.72) }
    }

    pub fn text(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0xf5f4ef, 1.0)
        } else {
            hex(0x1f1e1d, 1.0)
        }
    }

    pub fn secondary(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0xb3b0a6, 1.0)
        } else {
            hex(0x5e5c55, 1.0)
        }
    }

    pub fn tertiary(&self) -> Retained<NSColor> {
        if self.dark {
            hex(0x7d7a72, 1.0)
        } else {
            hex(0x9a978e, 1.0)
        }
    }

    pub fn hairline(&self) -> Retained<NSColor> {
        if self.dark { white(0.09) } else { black(0.09) }
    }

    /// 选中的行、按下的按钮垫的那层。
    pub fn selected(&self) -> Retained<NSColor> {
        if self.dark { white(0.10) } else { black(0.07) }
    }

    /// 鼠标停着的行、不强调的按钮垫的那层。
    pub fn control(&self) -> Retained<NSColor> {
        if self.dark { white(0.07) } else { black(0.045) }
    }

    /// 关着的开关的轨道。
    pub fn track(&self) -> Retained<NSColor> {
        if self.dark { white(0.16) } else { black(0.16) }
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
    let top = solid(shade(color, 0.20), 1.0);
    let bottom = solid(shade(color, -0.10), 1.0);
    match NSGradient::initWithStartingColor_endingColor(NSGradient::alloc(), &top, &bottom) {
        Some(gradient) => gradient.drawInBezierPath_angle(path, if flipped { 90.0 } else { -90.0 }),
        None => {
            solid(color, 1.0).setFill();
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

/// 一个开关：开着的时候轨道是 `tint` 的渐变并且发光。`area` 是轨道的范围。
pub fn switch(area: NSRect, on: bool, tint: Color, theme: &Theme, enabled: bool) {
    let radius = area.size.height / 2.0;
    let track = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius);
    if on {
        with_glow(tint, if enabled { 0.55 } else { 0.0 }, 8.0, || {
            solid(tint, 1.0).setFill();
            track.fill();
        });
        fill_gradient(&track, tint, true);
    } else {
        theme.track().setFill();
        track.fill();
    }
    let size = area.size.height - 4.0;
    let x = if on {
        area.origin.x + area.size.width - size - 2.0
    } else {
        area.origin.x + 2.0
    };
    let knob = NSBezierPath::bezierPathWithOvalInRect(rect(x, area.origin.y + 2.0, size, size));
    with_glow(Color::rgb(0, 0, 0), 0.30, 2.5, || {
        white(if enabled { 1.0 } else { 0.6 }).setFill();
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
    fn shading_moves_toward_white_or_black() {
        let base = Color::rgb(100, 100, 100);
        assert_eq!(shade(base, 0.0), base);
        assert_eq!(shade(base, 1.0), Color::rgb(255, 255, 255));
        assert_eq!(shade(base, -1.0), Color::rgb(0, 0, 0));
        assert!(shade(base, 0.2).r > base.r && shade(base, -0.2).r < base.r);
    }
}
