//! 一个边框窗口：透明、不接鼠标、不抢焦点，里面只有一圈线和一个写着名字的小标签。
//!
//! 它建出来之后只会被摆到别处、改大小、排次序、收起来，这个文件里没有任何销毁它的代码。
//!
//! 窗口本身的做法：
//! 没有标题栏、透明、没有阴影、不接鼠标、普通层级、关掉出现和消失的动画；
//! 线用视图背后那个图层的描边画，圆角和系统窗口一样是“连续曲线”，所以贴得上真窗口的角。

use std::cell::{Cell, RefCell};

use objc2::encode::{Encoding, RefEncode};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSColor, NSFont,
    NSFontAttributeName, NSForegroundColorAttributeName, NSGraphicsContext, NSNormalWindowLevel,
    NSResponder, NSStringDrawing, NSView, NSWindow, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowOrderingMode, NSWindowStyleMask,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};

use crate::ffi;
use crate::geom::Rect;
use crate::look::{Color, Look};

const TAG_HEIGHT: f64 = 18.0;
const TAG_PADDING: f64 = 9.0;
const TAG_RADIUS: f64 = 7.0;
const TAG_FONT: f64 = 11.0;

/// 系统窗口的圆角有多大。系统不告诉别的进程，这两个数是对着 Claude 的窗口配出来的：
/// macOS 26 起窗口的角变大了，之前的小。
pub fn window_corner_radius() -> f64 {
    if smooth_corners() { 18.0 } else { 9.0 }
}

/// macOS 26 起窗口的角是“连续曲线”，不是一段圆弧。
fn smooth_corners() -> bool {
    ffi::os_major().is_some_and(|major| major >= 26)
}

/// 一个边框该画成什么样。
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub color: Color,
    /// 线的粗细；0 就是不画线。
    pub width: f64,
    /// 标签上写的字；没有就是不要标签。
    pub label: Option<String>,
}

impl Style {
    pub fn of(look: &Look, name: &str) -> Self {
        Self {
            color: look.color,
            width: if look.border {
                f64::from(look.width)
            } else {
                0.0
            },
            label: look.label.then(|| name.to_owned()),
        }
    }
}

fn ns_color(color: Color) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(color.r) / 255.0,
        f64::from(color.g) / 255.0,
        f64::from(color.b) / 255.0,
        1.0,
    )
}

/// `CGColorRef` 指向的那个东西。只拿它的指针传来传去，不看里面。
#[repr(C)]
struct CGColor {
    _opaque: [u8; 0],
}

// SAFETY: `CGColorRef` 在 Objective-C 运行时里的类型编码就是“指向名叫 CGColor 的结构的指针”。
unsafe impl RefEncode for CGColor {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCACornerCurveContinuous: &'static NSString;
    static kCACornerCurveCircular: &'static NSString;
}

/// 设置视图背后那个图层的描边。没有引 QuartzCore 的绑定，这几个属性直接发消息去设。
fn set_ring(view: &NSView, color: Color, width: f64, radius: f64) {
    // SAFETY: `layer` 是 NSView 的属性，返回一个对象或者 nil。
    let layer: Option<Retained<AnyObject>> = unsafe { msg_send![view, layer] };
    let Some(layer) = layer else { return };
    let color = ns_color(color);
    let curve = if smooth_corners() && radius > 0.0 {
        // SAFETY: QuartzCore 导出的常量，进程存续期间一直有效。
        unsafe { kCACornerCurveContinuous }
    } else {
        // SAFETY: 同上。
        unsafe { kCACornerCurveCircular }
    };
    // SAFETY: `-[NSColor CGColor]` 返回的 CGColorRef 归 `color` 管，`color` 在这个块结束之前都活着，
    // 图层收下时会自己留一份。下面四个都是 CALayer 的属性设置方法，
    // 参数类型（CGColorRef、CGFloat、CGFloat、NSString）和它们的声明一致。
    unsafe {
        let cg: *const CGColor = msg_send![&*color, CGColor];
        let _: () = msg_send![&*layer, setBorderColor: cg];
        let _: () = msg_send![&*layer, setBorderWidth: width];
        let _: () = msg_send![&*layer, setCornerRadius: radius];
        let _: () = msg_send![&*layer, setCornerCurve: curve];
    }
}

struct TagIvars {
    text: RefCell<Retained<NSString>>,
    color: Cell<Color>,
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只多了一个画图方法，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TagIvars]
    struct Tag;

    impl Tag {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }
    }
);

impl Tag {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TagIvars {
            text: RefCell::new(NSString::new()),
            color: Cell::new(Color::rgb(0, 0, 0)),
        });
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(10.0, TAG_HEIGHT));
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 标签上的字用什么字体、什么颜色。压在浅色上用黑字，深色上用白字。
    fn attributes(color: Color) -> Retained<NSDictionary<NSString, AnyObject>> {
        let font = NSFont::boldSystemFontOfSize(TAG_FONT);
        let ink = if color.is_light() {
            NSColor::blackColor()
        } else {
            NSColor::whiteColor()
        };
        let font: &AnyObject = &font;
        let ink: &AnyObject = &ink;
        // SAFETY: AppKit 导出的两个常量字符串，进程存续期间一直有效。
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
        NSDictionary::from_slices(&keys, &[font, ink])
    }

    /// 写这几个字，标签要多宽。
    fn width_for(text: &NSString, color: Color) -> f64 {
        let attributes = Self::attributes(color);
        // SAFETY: 属性字典里的键和值的类型是这个方法要的（字体、颜色）。
        let size = unsafe { text.sizeWithAttributes(Some(&attributes)) };
        (size.width + 2.0 * TAG_PADDING).ceil()
    }

    fn set(&self, text: &str, color: Color) -> f64 {
        let text = NSString::from_str(text);
        let width = Self::width_for(&text, color);
        *self.ivars().text.borrow_mut() = text;
        self.ivars().color.set(color);
        self.setNeedsDisplay(true);
        width
    }

    fn draw(&self) {
        let ivars = self.ivars();
        let bounds = self.bounds();
        let color = ivars.color.get();
        let context = NSGraphicsContext::currentContext();
        if let Some(context) = &context {
            context.saveGraphicsState();
        }
        // 标签贴在窗口上沿往下挂：上面两个角是直的，下面两个角是圆的。
        // 画一个往上多出一截的圆角矩形，多出去的那截裁掉。
        NSBezierPath::bezierPathWithRect(bounds).addClip();
        let tall = NSRect::new(
            bounds.origin,
            NSSize::new(bounds.size.width, bounds.size.height + TAG_RADIUS),
        );
        ns_color(color).setFill();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(tall, TAG_RADIUS, TAG_RADIUS)
            .fill();
        let attributes = Self::attributes(color);
        let text = ivars.text.borrow();
        // SAFETY: 属性字典里的键和值的类型是这两个方法要的；正在 `drawRect:` 里，有当前的绘图上下文。
        unsafe {
            let size = text.sizeWithAttributes(Some(&attributes));
            let at = NSPoint::new(
                bounds.origin.x + (bounds.size.width - size.width) / 2.0,
                bounds.origin.y + (bounds.size.height - size.height) / 2.0,
            );
            text.drawAtPoint_withAttributes(at, Some(&attributes));
        }
        if let Some(context) = &context {
            context.restoreGraphicsState();
        }
    }
}

pub struct Border {
    window: Retained<NSWindow>,
    ring: Retained<NSView>,
    tag: Retained<Tag>,
    /// 上一次摆的时候用的圆角。换样式时接着用。
    radius: Cell<f64>,
}

impl Border {
    /// 建一个边框窗口，先不显示。整个进程里只有叠加层的池子往里添的时候会调到这里。
    pub fn new(mtm: MainThreadMarker, behavior: NSWindowCollectionBehavior) -> Self {
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(200.0, 120.0));
        // SAFETY: 在主线程上（有 `mtm`），参数都是普通的值。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: 窗口由这个结构留着，不要它在别处被关掉时自己释放。
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(false);
        window.setIgnoresMouseEvents(true);
        window.setLevel(NSNormalWindowLevel);
        window.setCollectionBehavior(behavior);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);

        let ring = NSView::initWithFrame(mtm.alloc(), rect);
        ring.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        ring.setWantsLayer(true);
        window.setContentView(Some(&ring));
        let tag = Tag::new(mtm);
        tag.setHidden(true);
        ring.addSubview(&tag);
        Self {
            window,
            ring,
            tag,
            radius: Cell::new(0.0),
        }
    }

    /// 这个窗口在窗口服务器里的编号。
    pub fn number(&self) -> Option<u32> {
        u32::try_from(self.window.windowNumber())
            .ok()
            .filter(|number| *number > 0)
    }

    /// 摆到 `frame`（AppKit 的坐标），排到编号为 `above` 的窗口的正上方，显示出来。
    pub fn place(&self, frame: Rect, style: &Style, radius: f64, above: u32) {
        self.window.setFrame_display(super::to_ns(frame), false);
        self.radius.set(radius);
        self.dress(style);
        self.raise(above);
    }

    /// 只重新排次序：排到编号为 `above` 的窗口的正上方。已经收起来的会因此显示出来。
    pub fn raise(&self, above: u32) {
        self.window
            .orderWindow_relativeTo(NSWindowOrderingMode::Above, above as isize);
    }

    /// 收起来。窗口还在，只是不显示。
    pub fn hide(&self) {
        self.window.orderOut(None);
    }

    /// 按样式重画：线的颜色和粗细、标签的字和位置。
    pub fn dress(&self, style: &Style) {
        set_ring(&self.ring, style.color, style.width, self.radius.get());
        match &style.label {
            None => self.tag.setHidden(true),
            Some(text) => {
                let size = self.ring.bounds().size;
                let width = self.tag.set(text, style.color).min(size.width);
                self.tag.setFrame(NSRect::new(
                    NSPoint::new(
                        ((size.width - width) / 2.0).round(),
                        size.height - TAG_HEIGHT,
                    ),
                    NSSize::new(width, TAG_HEIGHT),
                ));
                self.tag.setHidden(false);
            }
        }
    }
}
