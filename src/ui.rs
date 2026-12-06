//! 界面：所有碰 AppKit 的代码都在这个模块下面。`unsafe` 除了 `ffi` 就只允许出现在这里。
//!
//! 界面跑在单独的进程里（`ui <名字> <pid>`），监护进程自己仍然一个窗口都不建。这样万一界面出了岔子，
//! 让它退出就行：它名下的窗口由系统一次收干净，不会把窗口越攒越多。
//!
//! 这里是几样大家都用的小工具：起 AppKit、定时器、订阅通知、屏幕尺寸。

pub mod alert;
pub mod ax;
pub mod border;
pub mod chooser;
pub mod demo;
pub mod figures;
pub mod forward;
pub mod glow;
pub mod hotkey;
pub mod icon;
pub mod inspect;
pub mod links;
pub mod manager;
pub mod overlay;
pub mod status;
pub mod theme;
pub mod windows;

use std::ptr::NonNull;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBezierPath, NSBitmapImageFileType, NSColor,
    NSGraphicsContext, NSScreen, NSView,
};
use objc2_foundation::{
    NSBundle, NSDictionary, NSNotification, NSNotificationCenter, NSNotificationName,
    NSOperationQueue, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};

use crate::geom::Rect;

/// 订阅一个通知之后拿到的凭据。留着它，订阅就一直有效。
pub(crate) type Subscription = Retained<ProtocolObject<dyn NSObjectProtocol>>;

/// 起 AppKit。不在主线程上就起不了。
pub(crate) fn start(
    policy: NSApplicationActivationPolicy,
) -> Option<(MainThreadMarker, Retained<NSApplication>)> {
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(policy);
    Some((mtm, app))
}

/// 不上屏，把一个视图（连同它里面的控件）画成一张 PNG。探测用：不需要屏幕亮着，锁屏时也能看界面长什么样。
/// 窗口自己的底色画不出来（那是窗口服务器合成的），所以先垫一层灰度是 `shade` 的底。
pub(crate) fn write_png(view: &NSView, shade: f64, out: &std::path::Path) -> Result<(), String> {
    view.layoutSubtreeIfNeeded();
    let bounds = view.bounds();
    let bitmap = view
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .ok_or("Can't create the bitmap")?;
    if let Some(context) = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap) {
        let before = NSGraphicsContext::currentContext();
        NSGraphicsContext::setCurrentContext(Some(&context));
        NSColor::colorWithSRGBRed_green_blue_alpha(shade, shade, shade, 1.0).setFill();
        NSBezierPath::fillRect(bounds);
        context.flushGraphics();
        NSGraphicsContext::setCurrentContext(before.as_deref());
    }
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &bitmap);
    // SAFETY: 属性字典是空的。
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .ok_or("Can't convert it to PNG")?;
    let path = out.to_str().ok_or("The output path is not UTF-8")?;
    if png.writeToFile_atomically(&NSString::from_str(path), true) {
        Ok(())
    } else {
        Err(format!("Can't write {path}"))
    }
}

/// 本地时间现在比 UTC 快多少秒（东八区是 28800）。问不出来就当成 UTC。
pub(crate) fn zone_secs() -> i64 {
    // SAFETY: 传空指针只是问现在几点。
    let now: libc::time_t = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: 两个指针都指向这个函数里的变量；成了才去读它写的东西。
    if unsafe { libc::localtime_r(&now, tm.as_mut_ptr()) }.is_null() {
        return 0;
    }
    // SAFETY: 上面成了，这块已经被填好。
    unsafe { tm.assume_init() }.tm_gmtoff
}

/// 过 `seconds` 秒在主线程上调一次 `f`。只调一次：要接着调的，在 `f` 里再定下一次。
pub(crate) fn after(seconds: f64, f: impl Fn() + 'static) -> Retained<NSTimer> {
    let block = RcBlock::new(move |_: NonNull<NSTimer>| f());
    // SAFETY: 定时器挂在当前（主）线程的运行循环上，块只会在这个线程上被调用；
    // 块由定时器留着一份，定时器由运行循环留着，到它失效为止。
    let timer = unsafe { NSTimer::timerWithTimeInterval_repeats_block(seconds, false, &block) };
    // 用“通用”模式：菜单开着、窗口在拖的时候运行循环换了模式，定时器照样要走，
    // 不然“到点自己退出”这种保险会被一个开着的菜单卡住。
    // SAFETY: 定时器和模式名都是有效对象。
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    timer
}

/// 订阅 `center` 上名叫 `name` 的通知，每来一次在主线程上调一次 `f`。
pub(crate) fn on(
    center: &NSNotificationCenter,
    name: &NSNotificationName,
    f: impl Fn() + 'static,
) -> Subscription {
    let block = RcBlock::new(move |_: NonNull<NSNotification>| f());
    // SAFETY: 指定了主队列，块只会在主线程上被调用；通知中心留着块的一份。
    unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(name),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    }
}

/// 系统认为这个进程的应用标识是什么。不在应用包里的可执行文件，靠的是嵌在文件里的那份 Info.plist。
pub(crate) fn identifier() -> Option<String> {
    Some(NSBundle::mainBundle().bundleIdentifier()?.to_string())
}

/// 主屏（两套坐标的原点都在它上面）的高度。
pub(crate) fn main_height(mtm: MainThreadMarker) -> Option<f64> {
    let first = NSScreen::screens(mtm).firstObject()?;
    Some(first.frame().size.height)
}

/// 每块屏幕的范围，窗口服务器的坐标。
pub(crate) fn displays(mtm: MainThreadMarker) -> Vec<Rect> {
    let Some(height) = main_height(mtm) else {
        return Vec::new();
    };
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| from_ns(screen.frame()).flipped(height))
        .collect()
}

pub(crate) fn to_ns(rect: Rect) -> NSRect {
    NSRect::new(NSPoint::new(rect.x, rect.y), NSSize::new(rect.w, rect.h))
}

pub(crate) fn from_ns(rect: NSRect) -> Rect {
    Rect::new(
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
    )
}
