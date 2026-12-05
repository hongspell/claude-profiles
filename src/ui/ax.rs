//! 辅助功能（读屏）要用的两样小工具，和一个探测。
//!
//! 自己画出来的字，读屏是看不见的：[`describe`] 把它们连同位置报上去，和视图里真的控件排在一起。
//! [`tree`] 是探测用的：把一个窗口交给辅助功能的那棵树打印出来——读屏的人能听到什么、每样东西在哪。
//! 问的是我们自己进程里的对象，所以不需要“辅助功能”权限，窗口也不用上屏。

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{msg_send, sel};
use objc2_app_kit::{NSAccessibilityElement, NSAccessibilityStaticTextRole, NSView, NSWindow};
use objc2_foundation::{NSArray, NSRect, NSString};

/// 告诉辅助功能这个视图里有什么：`said` 是画出来的字和各自的位置
/// （在这个视图自己的坐标里），和视图里真的控件排在一起；`controls_first` 决定谁在前。
pub fn describe(view: &NSView, said: &[(String, NSRect)], controls_first: bool) {
    let parent: &AnyObject = view;
    let height = view.bounds().size.height;
    let texts = said.iter().map(|(text, frame)| {
        // SAFETY: 角色是 AppKit 导出的常量；父对象是一个视图，辅助功能认它。
        let element = unsafe {
            NSAccessibilityElement::accessibilityElementWithRole_frame_label_parent(
                NSAccessibilityStaticTextRole,
                *frame,
                Some(&NSString::from_str(text)),
                Some(parent),
            )
        };
        // 上面那个“frame”其实是屏幕坐标，窗口一挪就不对了；换成“在父视图里的位置”，系统自己会跟着算。
        // 这个位置按 y 往上长的坐标算，而我们的视图都是 y 往下长的。
        if let Some(element) = element.downcast_ref::<NSAccessibilityElement>() {
            let mut inside = *frame;
            if view.isFlipped() {
                inside.origin.y = height - frame.origin.y - frame.size.height;
            }
            element.setAccessibilityFrameInParentSpace(inside);
        }
        element
    });
    let subviews = view.subviews();
    let controls = subviews
        .iter()
        .map(|view| Retained::into_super(Retained::into_super(Retained::into_super(view))));
    let children: Vec<Retained<AnyObject>> = if controls_first {
        controls.chain(texts).collect()
    } else {
        texts.chain(controls).collect()
    };
    let children = NSArray::from_retained_slice(&children);
    // SAFETY: `setAccessibilityChildren:` 收一个数组，里面都是能当辅助功能元素的对象。
    unsafe {
        let _: () = msg_send![view, setAccessibilityChildren: &*children];
    }
}

/// 最多往下走这么多层，防着万一有环。
const DEPTH: usize = 12;

fn responds(object: &AnyObject, selector: objc2::runtime::Sel) -> bool {
    // SAFETY: 所有 NSObject 的后代都认 `respondsToSelector:`，参数是一个选择器，返回 BOOL。
    unsafe { msg_send![object, respondsToSelector: selector] }
}

fn text(object: &AnyObject, selector: objc2::runtime::Sel) -> Option<String> {
    if !responds(object, selector) {
        return None;
    }
    // SAFETY: 调用前确认过对象认这个选择器；这几个辅助功能属性没有参数，返回一个对象或者空。
    let value: Option<Retained<AnyObject>> =
        unsafe { msg_send![object, performSelector: selector] };
    let value = value?;
    // SAFETY: 所有对象都认 `description`，返回一个字符串。
    let said: Retained<NSString> = unsafe { msg_send![&*value, description] };
    let said = said.to_string();
    (!said.is_empty()).then_some(said)
}

fn walk(object: &AnyObject, window: NSRect, depth: usize, lines: &mut Vec<String>) {
    if depth > DEPTH {
        return;
    }
    let role = text(object, sel!(accessibilityRole));
    // SAFETY: 确认过对象认这个选择器；它没有参数，返回 BOOL。
    let element: bool = responds(object, sel!(isAccessibilityElement))
        && unsafe { msg_send![object, isAccessibilityElement] };
    let mut next = depth;
    if element && let Some(role) = role {
        // SAFETY: 认 `accessibilityRole` 的对象也认 `accessibilityFrame`；没有参数，返回屏幕坐标里的一个矩形。
        let frame: NSRect = if responds(object, sel!(accessibilityFrame)) {
            unsafe { msg_send![object, accessibilityFrame] }
        } else {
            NSRect::ZERO
        };
        // 换成“离窗口左上角多远”，和画图时用的坐标一样，好对。
        let x = frame.origin.x - window.origin.x;
        let y = window.origin.y + window.size.height - frame.origin.y - frame.size.height;
        let mut line = format!(
            "{}{role} {} at {x:.0},{y:.0} {:.0}x{:.0}",
            "  ".repeat(depth),
            object.class().name().to_string_lossy(),
            frame.size.width,
            frame.size.height
        );
        for (name, selector) in [
            ("label", sel!(accessibilityLabel)),
            ("title", sel!(accessibilityTitle)),
            ("value", sel!(accessibilityValue)),
        ] {
            if let Some(said) = text(object, selector) {
                line.push_str(&format!(" {name}={said:?}"));
            }
        }
        // SAFETY: 确认过对象认这个选择器；它没有参数，返回 BOOL。
        let enabled: bool = !responds(object, sel!(isAccessibilityEnabled))
            || unsafe { msg_send![object, isAccessibilityEnabled] };
        if !enabled {
            line.push_str(" disabled");
        }
        lines.push(line);
        next += 1;
    }
    if !responds(object, sel!(accessibilityChildren)) {
        return;
    }
    // SAFETY: 确认过对象认这个选择器；它没有参数，返回一个数组或者空。
    let children: Option<Retained<NSArray<AnyObject>>> =
        unsafe { msg_send![object, accessibilityChildren] };
    for child in children.iter().flat_map(|children| children.iter()) {
        walk(&child, window, next, lines);
    }
}

/// 这个窗口里辅助功能看得到的所有东西，一样一行，缩进表示谁在谁里面。
pub fn tree(window: &NSWindow) -> Vec<String> {
    let mut lines = Vec::new();
    let root: &AnyObject = window;
    walk(root, window.frame(), 0, &mut lines);
    lines
}
