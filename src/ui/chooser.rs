//! 问人“这条链接交给哪个 Claude”的那个框。
//!
//! 去处不多（三个以内）时一人一个按钮，点一下就完事；多了就换成一个下拉列表加“打开”。
//! 默认的那个总是回车键对应的，Esc 是取消。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use objc2::MainThreadOnly;
use objc2::rc::Retained;
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSPopUpButton};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

/// 一人一个按钮最多到几个去处。
const BUTTONS_UP_TO: usize = 3;
const ESCAPE: &str = "\u{1b}";
/// 测试替人按按钮之前等多久：等框真的进了模态循环。
const PRESS_AFTER_SECS: f64 = 0.4;

/// 人是怎么答的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picked {
    /// 选了第几个。
    Option(usize),
    Cancelled,
    /// 到了给定的时限，自己关掉的。
    TimedOut,
}

/// 弹出来问，等人答了才返回。`default` 是默认选中的那个。
///
/// `auto_close` 是测试用的：过这么多秒自己关掉。
/// `press` 也是测试用的：框出来之后替人按下标题是它的那个按钮（去处多到用下拉列表时，是先在列表里选中它再按“打开”）。
/// 走的是按钮自己的点击动作，所以按钮次序、列表下标和返回值之间的对应关系都被走到了。
pub fn ask(
    app: &Retained<NSApplication>,
    title: &str,
    detail: &str,
    options: &[String],
    default: usize,
    auto_close: Option<u64>,
    press: Option<&str>,
) -> Picked {
    let mtm = app.mtm();
    let default = default.min(options.len().saturating_sub(1));
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(detail));

    // 按钮的次序：第一个是回车对应的默认按钮。`order[i]` 是第 i 个按钮代表哪个去处。
    let mut order: Vec<usize> = Vec::new();
    let mut popup = None;
    if options.len() <= BUTTONS_UP_TO {
        order.push(default);
        order.extend((0..options.len()).filter(|index| *index != default));
        for index in &order {
            alert.addButtonWithTitle(&NSString::from_str(&options[*index]));
        }
    } else {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(260.0, 26.0));
        let list = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(mtm), frame, false);
        for option in options {
            list.addItemWithTitle(&NSString::from_str(option));
        }
        list.selectItemAtIndex(default as isize);
        alert.setAccessoryView(Some(&list));
        alert.addButtonWithTitle(&NSString::from_str("打开"));
        popup = Some(list);
    }
    let cancel = alert.addButtonWithTitle(&NSString::from_str("取消"));
    cancel.setKeyEquivalent(&NSString::from_str(ESCAPE));
    let cancel_at = alert.buttons().len() - 1;

    let timed_out = Rc::new(Cell::new(false));
    if let Some(secs) = auto_close {
        let flag = timed_out.clone();
        let app = app.clone();
        let _ = super::after(secs as f64, move || {
            flag.set(true);
            app.abortModal();
        });
        // 主线程万一卡住，还有另一个线程兜底。
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs + 3));
            std::process::exit(1);
        });
    }

    if let Some(wanted) = press {
        let wanted = NSString::from_str(wanted);
        let buttons = alert.buttons();
        let list = popup.clone();
        let _ = super::after(PRESS_AFTER_SECS, move || {
            if let Some(button) = buttons
                .iter()
                .find(|button| button.title().isEqualToString(&wanted))
            {
                // SAFETY：在主线程上，发送者传空是允许的。
                unsafe { button.performClick(None) };
            } else if let (Some(list), Some(open)) = (&list, buttons.iter().next()) {
                list.selectItemWithTitle(&wanted);
                if list
                    .titleOfSelectedItem()
                    .is_some_and(|title| title.isEqualToString(&wanted))
                {
                    // SAFETY：同上。
                    unsafe { open.performClick(None) };
                }
            }
        });
    }

    // 人刚点了一条链接，这个框应该出现在最前面。
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let response = alert.runModal();
    if timed_out.get() {
        return Picked::TimedOut;
    }
    let button = usize::try_from(response - NSAlertFirstButtonReturn).ok();
    match (button, popup) {
        (Some(button), _) if button == cancel_at => Picked::Cancelled,
        (Some(0), Some(list)) => usize::try_from(list.indexOfSelectedItem())
            .ok()
            .filter(|index| *index < options.len())
            .map_or(Picked::Cancelled, Picked::Option),
        (Some(button), None) => order
            .get(button)
            .map_or(Picked::Cancelled, |index| Picked::Option(*index)),
        _ => Picked::Cancelled,
    }
}
