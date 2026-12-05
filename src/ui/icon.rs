//! 应用图标：深色的圆角方块上，左右错开的两个半圆——左边珊瑚色，右边白的。
//!
//! 图标是画出来的，不是哪里画好了存着的图：`probe render icon <出路径>` 把它画成各个尺寸，
//! 装成一个 `.icns`（出路径以 `.png` 结尾的话，只出一张最大的 PNG，看样子用）。
//! 出来的文件提交在 `resources/icon.icns`，装管理应用的时候带进去。改了这里的画法要重新出一次。

use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSDeviceRGBColorSpace,
    NSGradient, NSGradientDrawingOptions, NSGraphicsContext,
};
use objc2_foundation::{NSArray, NSDictionary, NSPoint};

use super::theme::{inset, rect, rounded};

/// `.icns` 里的每一张：类型码，和这张图的边长（像素）。后四张是给高分屏的（同样的像素数，另一个类型码）。
/// 最大到 512：程序坞和访达里用不到更大的，文件也小一半。
const SIZES: [(&[u8; 4], isize); 9] = [
    (b"icp4", 16),
    (b"icp5", 32),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic11", 32),
    (b"ic12", 64),
    (b"ic13", 256),
    (b"ic14", 512),
];

fn hex(rgb: u32, alpha: f64) -> Retained<NSColor> {
    let part = |shift: u32| f64::from((rgb >> shift) & 0xff) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(part(16), part(8), part(0), alpha)
}

fn gradient(colors: &[u32]) -> Option<Retained<NSGradient>> {
    let colors: Vec<Retained<NSColor>> = colors.iter().map(|rgb| hex(*rgb, 1.0)).collect();
    NSGradient::initWithColors(NSGradient::alloc(), &NSArray::from_retained_slice(&colors))
}

/// 在当前的绘图上下文里画一张边长 `side` 的图标（原点在左下角）。
fn draw(side: f64) {
    // 系统图标的格子：1024 的画布上，圆角方块占中间 824，四周留白。
    let unit = side / 1024.0;
    let plate = rect(100.0 * unit, 100.0 * unit, 824.0 * unit, 824.0 * unit);
    let shape = rounded(plate, 185.0 * unit);
    // 从上到下由深灰到近黑。
    if let Some(ground) = gradient(&[0x0026_262e, 0x000b_0b0e]) {
        ground.drawInBezierPath_angle(&shape, -90.0);
    }
    // 左上角一团很淡的珊瑚色的光，只在方块里面。
    let context = NSGraphicsContext::currentContext();
    if let Some(context) = &context {
        context.saveGraphicsState();
    }
    shape.addClip();
    let glow = NSGradient::initWithStartingColor_endingColor(
        NSGradient::alloc(),
        &hex(0x00ef_9778, 0.30),
        &hex(0x00ef_9778, 0.0),
    );
    if let Some(glow) = glow {
        let center = NSPoint::new(
            plate.origin.x + plate.size.width * 0.30,
            plate.origin.y + plate.size.height * 0.70,
        );
        glow.drawFromCenter_radius_toCenter_radius_options(
            center,
            0.0,
            center,
            plate.size.width * 0.62,
            NSGradientDrawingOptions(0),
        );
    }
    if let Some(context) = &context {
        context.restoreGraphicsState();
    }
    // 贴着边的一圈很淡的亮线：方块像是有一点厚度。
    let line = 7.0 * unit;
    let rim = rounded(inset(plate, line / 2.0), 185.0 * unit - line / 2.0);
    rim.setLineWidth(line);
    hex(0x00ff_ffff, 0.13).setStroke();
    rim.stroke();

    // 两个半圆画在方块里 160 见方的格子上：左半个圆心偏上，右半个偏下。
    let cell = plate.size.width / 160.0;
    let half = |cx: f64, cy: f64, from: f64| {
        let center = NSPoint::new(
            plate.origin.x + cx * cell,
            plate.origin.y + (160.0 - cy) * cell,
        );
        let path = NSBezierPath::bezierPath();
        path.appendBezierPathWithArcWithCenter_radius_startAngle_endAngle(
            center,
            44.0 * cell,
            from,
            from + 180.0,
        );
        path.closePath();
        path
    };
    if let Some(coral) = gradient(&[0x00ff_b08f, 0x00e8_825f, 0x00b9_532f]) {
        coral.drawInBezierPath_angle(&half(76.0, 74.0, 90.0), -90.0);
    }
    if let Some(white) = gradient(&[0x00ff_ffff, 0x00c9_c9d3]) {
        white.drawInBezierPath_angle(&half(84.0, 86.0, 270.0), -90.0);
    }
}

/// 画一张边长 `side` 像素的图标，出 PNG 的字节。
pub fn png(side: isize) -> Result<Vec<u8>, String> {
    // SAFETY: 位图的内存让它自己分配（`planes` 是空指针）；其余参数是一张 8 位、带透明度的 RGB 图的写法。
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            side,
            side,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }
    .ok_or("Can't create the bitmap")?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)
        .ok_or("Can't draw into the bitmap")?;
    let before = NSGraphicsContext::currentContext();
    NSGraphicsContext::setCurrentContext(Some(&context));
    draw(side as f64);
    context.flushGraphics();
    NSGraphicsContext::setCurrentContext(before.as_deref());
    // SAFETY: 属性字典是空的。
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .ok_or("Can't convert it to PNG")?;
    Ok(data.to_vec())
}

/// 一段数据前面要写的长度：连同 8 个字节的头一起算，大端。
fn length(bytes: usize) -> Result<[u8; 4], String> {
    u32::try_from(bytes + 8)
        .map(u32::to_be_bytes)
        .map_err(|_| "The icon is too large".to_owned())
}

/// 把各个尺寸装成一个 `.icns`：文件头，然后一张接一张，每张前面是类型码和长度。
pub fn icns() -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    for (kind, side) in SIZES {
        let png = png(side)?;
        body.extend_from_slice(kind);
        body.extend_from_slice(&length(png.len())?);
        body.extend_from_slice(&png);
    }
    let mut file = b"icns".to_vec();
    file.extend_from_slice(&length(body.len())?);
    file.extend_from_slice(&body);
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_counts_its_own_header() {
        assert_eq!(length(0), Ok([0, 0, 0, 8]));
        assert_eq!(length(0x0102), Ok([0, 0, 1, 0x0a]));
    }
}
