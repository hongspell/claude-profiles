//! 提示框：从 Dock 启动出了问题时，包装应用用它把原因告诉人。
//!
//! 只在出问题的时候才会走到这里。启动顺利的话，包装应用一个窗口都不建就退出了。

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use objc2_app_kit::{NSAlert, NSAlertSecondButtonReturn, NSApplicationActivationPolicy};
use objc2_foundation::NSString;

/// 提示框是怎么关掉的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 点了“好”，或者按了回车、Esc。
    Dismissed,
    /// 点了第二个按钮。
    Second,
    /// 到了给定的时限，自己关掉的。
    TimedOut,
}

/// 弹一个提示框，等它被关掉才返回。起不了界面（不在主线程上）时返回 `None`。
///
/// `auto_close` 是测试用的：过这么多秒自己关掉，免得没人点的时候一直留着一个窗口和一个进程。
pub fn show(
    title: &str,
    text: &str,
    second_button: Option<&str>,
    auto_close: Option<u64>,
) -> Option<Answer> {
    let (mtm, app) = super::start(NSApplicationActivationPolicy::Accessory)?;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    if let Some(second) = second_button {
        alert.addButtonWithTitle(&NSString::from_str(second));
    }

    let timed_out = Rc::new(Cell::new(false));
    if let Some(secs) = auto_close {
        let flag = timed_out.clone();
        let app = app.clone();
        // 定时器挂在“通用”模式上，提示框开着的时候照样会走。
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

    // 人刚点了这个应用的图标，提示框应该出现在最前面。
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let response = alert.runModal();
    Some(if timed_out.get() {
        Answer::TimedOut
    } else if response == NSAlertSecondButtonReturn {
        Answer::Second
    } else {
        Answer::Dismissed
    })
}
