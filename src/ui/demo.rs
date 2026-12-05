//! 一个按剧本动的测试窗口：`probe test-window <秒> [设置和步骤…]`。
//!
//! 边框要跟的是别的进程的窗口，测试它就得有一个真的、会动的窗口。用真 Claude 来测又慢又有副作用，
//! 所以这里自己开一个：按命令行上写的步骤移动、缩放、最小化、开新窗口，到点自己结束。
//!
//! 标准输出上每件事一行，测试靠它知道窗口编号、哪一步做完了：
//!
//! ```text
//! pid 1234
//! window 1 5678        第 1 个窗口，窗口服务器里的编号是 5678
//! done 3 move:300,200  第 3 步做完了
//! bye
//! ```

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::NSString;

use crate::geom::Rect;

/// 滑动、拉伸时每一小步隔多久。和屏幕刷新差不多，像是手在拖。
const FRAME_MS: u64 = 16;

pub const USAGE: &str = "probe test-window <seconds> [setting…] [step…]
Settings:
  regular            act as a regular app (in the Dock, can be activated, can go full screen); the default is a background app that stays out of the Dock
  plain              an ordinary window that stays in the space where it appeared; the default is visible in every space (above full-screen apps too)
  at:<x>,<y>,<w>,<h>  position and size of the first window; default 80,120,480,320
Steps (coordinates are window-server coordinates: origin at the top left of the main screen, y pointing down):
  wait:<ms>
  move:<x>,<y>             move there in one step
  size:<w>,<h>             resize in one step, keeping the top left corner in place
  glide:<x>,<y>,<ms>       glide there in many small steps, like a hand dragging
  stretch:<w>,<h>,<ms>     resize in many small steps
  mini | unmini            minimize, restore
  hide | unhide            hide the whole app, show it again
  full                     enter or leave full screen (needs regular and plain)
  open                     open another window; later steps act on it
  use:<n>                  later steps act on window number n
  close                    close the current window
  front | back             order the current window frontmost, backmost
  activate                 activate this app
  quit                     quit";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Wait(u64),
    Move(f64, f64),
    Size(f64, f64),
    Glide(f64, f64, u64),
    Stretch(f64, f64, u64),
    Mini,
    Unmini,
    Hide,
    Unhide,
    Full,
    Open,
    Use(usize),
    Close,
    Front,
    Back,
    Activate,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Setup {
    pub regular: bool,
    pub plain: bool,
    pub at: Rect,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            regular: false,
            plain: false,
            at: Rect::new(80.0, 120.0, 480.0, 320.0),
        }
    }
}

fn numbers<const N: usize>(text: &str) -> Option<[f64; N]> {
    let mut out = [0.0; N];
    let mut parts = text.split(',');
    for slot in &mut out {
        *slot = parts.next()?.trim().parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// 把命令行上的词分成设置和步骤。有一个看不懂就整个不算。
pub fn parse(words: &[&str]) -> Result<(Setup, Vec<Step>), String> {
    let mut setup = Setup::default();
    let mut steps = Vec::new();
    for word in words {
        let (head, tail) = word.split_once(':').unwrap_or((word, ""));
        let bad = || format!("Can't make sense of {word:?}");
        let step = match (head, tail) {
            ("regular", "") => {
                setup.regular = true;
                continue;
            }
            ("plain", "") => {
                setup.plain = true;
                continue;
            }
            ("at", spec) => {
                let [x, y, w, h] = numbers(spec).ok_or_else(bad)?;
                setup.at = Rect::new(x, y, w, h);
                continue;
            }
            ("wait", ms) => Step::Wait(ms.parse().map_err(|_| bad())?),
            ("move", spec) => {
                let [x, y] = numbers(spec).ok_or_else(bad)?;
                Step::Move(x, y)
            }
            ("size", spec) => {
                let [w, h] = numbers(spec).ok_or_else(bad)?;
                Step::Size(w, h)
            }
            ("glide", spec) => {
                let [x, y, ms] = numbers(spec).ok_or_else(bad)?;
                Step::Glide(x, y, ms.max(0.0) as u64)
            }
            ("stretch", spec) => {
                let [w, h, ms] = numbers(spec).ok_or_else(bad)?;
                Step::Stretch(w, h, ms.max(0.0) as u64)
            }
            ("use", index) => Step::Use(
                index
                    .parse::<usize>()
                    .ok()
                    .filter(|index| *index >= 1)
                    .ok_or_else(bad)?,
            ),
            ("mini", "") => Step::Mini,
            ("unmini", "") => Step::Unmini,
            ("hide", "") => Step::Hide,
            ("unhide", "") => Step::Unhide,
            ("full", "") => Step::Full,
            ("open", "") => Step::Open,
            ("close", "") => Step::Close,
            ("front", "") => Step::Front,
            ("back", "") => Step::Back,
            ("activate", "") => Step::Activate,
            ("quit", "") => Step::Quit,
            _ => return Err(bad()),
        };
        steps.push(step);
    }
    Ok((setup, steps))
}

/// 从 `from` 到 `to` 分成若干小步，每步隔 [`FRAME_MS`]。最后一步正好落在 `to` 上。
fn in_between(from: (f64, f64), to: (f64, f64), ms: u64) -> Vec<(f64, f64)> {
    let count = (ms / FRAME_MS).max(1);
    (1..=count)
        .map(|n| {
            let t = n as f64 / count as f64;
            // 取整到点：窗口位置落在半个点上，系统会自己挪，反而对不上。
            (
                (from.0 + (to.0 - from.0) * t).round(),
                (from.1 + (to.1 - from.1) * t).round(),
            )
        })
        .collect()
}

/// 队列里排着的一件事：做一步，或者报告“第几步做完了”。
enum Item {
    Do(Step),
    Report(usize),
}

struct Demo {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    setup: Setup,
    words: Vec<String>,
    windows: RefCell<Vec<Retained<NSWindow>>>,
    current: Cell<usize>,
    queue: RefCell<VecDeque<Item>>,
}

impl Demo {
    fn main_height(&self) -> f64 {
        super::main_height(self.mtm).unwrap_or(0.0)
    }

    fn window(&self) -> Option<Retained<NSWindow>> {
        self.windows.borrow().get(self.current.get()).cloned()
    }

    /// 当前窗口的位置和大小，窗口服务器的坐标。
    fn frame(&self) -> Option<Rect> {
        let window = self.window()?;
        Some(super::from_ns(window.frame()).flipped(self.main_height()))
    }

    fn set_frame(&self, frame: Rect) {
        if let Some(window) = self.window() {
            window.setFrame_display(super::to_ns(frame.flipped(self.main_height())), true);
        }
    }

    fn open(&self) {
        let index = self.windows.borrow().len();
        let offset = 32.0 * index as f64;
        let at = Rect::new(
            self.setup.at.x + offset,
            self.setup.at.y + offset,
            self.setup.at.w,
            self.setup.at.h,
        );
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable;
        // SAFETY: 在主线程上（有 `mtm`），参数都是普通的值。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                self.mtm.alloc(),
                super::to_ns(at.flipped(self.main_height())),
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: 窗口由 `self.windows` 留着，关掉时不要它自己再释放一次。
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str(&format!(
            "claude-profiles test window {}",
            index + 1
        )));
        window.setCollectionBehavior(if self.setup.plain {
            NSWindowCollectionBehavior::FullScreenPrimary
        } else {
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
        });
        // 上面给的是内容区的大小，标题栏另算；这里按整个窗口再摆一次，位置和大小就和剧本写的一致。
        window.setFrame_display(super::to_ns(at.flipped(self.main_height())), true);
        window.orderFrontRegardless();
        println!("window {} {}", index + 1, window.windowNumber());
        self.windows.borrow_mut().push(window);
        self.current.set(index);
    }

    /// 做一步。要等的时间（毫秒）由返回值给出。
    fn perform(&self, step: Step) -> u64 {
        match step {
            Step::Wait(ms) => return ms,
            Step::Move(x, y) => {
                if let Some(frame) = self.frame() {
                    self.set_frame(Rect::new(x, y, frame.w, frame.h));
                }
            }
            Step::Size(w, h) => {
                if let Some(frame) = self.frame() {
                    self.set_frame(Rect::new(frame.x, frame.y, w, h));
                }
            }
            Step::Glide(x, y, ms) => {
                if let Some(frame) = self.frame() {
                    let mut queue = self.queue.borrow_mut();
                    for (x, y) in in_between((frame.x, frame.y), (x, y), ms).into_iter().rev() {
                        queue.push_front(Item::Do(Step::Wait(FRAME_MS)));
                        queue.push_front(Item::Do(Step::Move(x, y)));
                    }
                }
            }
            Step::Stretch(w, h, ms) => {
                if let Some(frame) = self.frame() {
                    let mut queue = self.queue.borrow_mut();
                    for (w, h) in in_between((frame.w, frame.h), (w, h), ms).into_iter().rev() {
                        queue.push_front(Item::Do(Step::Wait(FRAME_MS)));
                        queue.push_front(Item::Do(Step::Size(w, h)));
                    }
                }
            }
            Step::Mini => {
                if let Some(window) = self.window() {
                    window.miniaturize(None);
                }
            }
            Step::Unmini => {
                if let Some(window) = self.window() {
                    window.deminiaturize(None);
                }
            }
            Step::Hide => self.app.hide(None),
            Step::Unhide => self.app.unhideWithoutActivation(),
            Step::Full => {
                if let Some(window) = self.window() {
                    window.toggleFullScreen(None);
                }
            }
            Step::Open => self.open(),
            Step::Use(index) => {
                if index <= self.windows.borrow().len() {
                    self.current.set(index - 1);
                }
            }
            Step::Close => {
                if let Some(window) = self.window() {
                    window.close();
                }
            }
            Step::Front => {
                if let Some(window) = self.window() {
                    window.orderFrontRegardless();
                }
            }
            Step::Back => {
                if let Some(window) = self.window() {
                    window.orderBack(None);
                }
            }
            Step::Activate => {
                #[allow(deprecated)]
                self.app.activateIgnoringOtherApps(true);
            }
            Step::Quit => bye(),
        }
        0
    }
}

fn bye() -> ! {
    println!("bye");
    std::process::exit(0)
}

/// 把队列里的事一件件做下去，碰到要等的就定个时回来接着做。
fn pump(demo: &Rc<Demo>) {
    loop {
        let next = demo.queue.borrow_mut().pop_front();
        match next {
            // 剧本演完了：窗口留着，等到点。
            None => return,
            Some(Item::Report(index)) => {
                let word = demo.words.get(index).map_or("", String::as_str);
                println!("done {} {word}", index + 1);
            }
            Some(Item::Do(step)) => {
                let wait = demo.perform(step);
                if wait > 0 {
                    let again = demo.clone();
                    // 定时器由运行循环留着，到点触发一次就自己失效。
                    let _ = super::after(wait as f64 / 1000.0, move || pump(&again));
                    return;
                }
            }
        }
    }
}

pub fn run(secs: u64, words: &[&str]) -> ExitCode {
    let (setup, steps) = match parse(words) {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("{why}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let policy = if setup.regular {
        NSApplicationActivationPolicy::Regular
    } else {
        NSApplicationActivationPolicy::Accessory
    };
    let Some((mtm, app)) = super::start(policy) else {
        eprintln!("The UI can only start on the main thread");
        return ExitCode::FAILURE;
    };
    if super::main_height(mtm).is_none() {
        eprintln!("No screen, so no window can be opened");
        return ExitCode::FAILURE;
    }
    // 步骤词和步骤一一对应（设置词不算），报告“做完了”时带上原话。
    let step_words: Vec<String> = words
        .iter()
        .filter(|word| parse(&[word]).is_ok_and(|(_, steps)| !steps.is_empty()))
        .map(|word| (*word).to_owned())
        .collect();
    let queue = steps
        .into_iter()
        .enumerate()
        .flat_map(|(index, step)| [Item::Do(step), Item::Report(index)])
        .collect();
    let demo = Rc::new(Demo {
        mtm,
        app: app.clone(),
        setup,
        words: step_words,
        windows: RefCell::new(Vec::new()),
        current: Cell::new(0),
        queue: RefCell::new(queue),
    });
    println!("pid {}", std::process::id());
    demo.open();

    // 到点自己结束。主线程万一卡住（比如全屏切换的动画里），还有另一个线程兜底。
    let _lifetime = super::after(secs as f64, || bye());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(secs + 3));
        std::process::exit(0);
    });
    let first = demo.clone();
    let _kick = super::after(0.0, move || pump(&first));
    app.run();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_steps_are_told_apart() {
        let (setup, steps) = parse(&[
            "regular",
            "at:10,20,300,200",
            "wait:500",
            "move:30,40",
            "glide:100,200,320",
            "open",
            "use:1",
            "stretch:640,480,160",
            "mini",
            "quit",
        ])
        .expect("看得懂");
        assert!(setup.regular && !setup.plain);
        assert_eq!(setup.at, Rect::new(10.0, 20.0, 300.0, 200.0));
        assert_eq!(
            steps,
            [
                Step::Wait(500),
                Step::Move(30.0, 40.0),
                Step::Glide(100.0, 200.0, 320),
                Step::Open,
                Step::Use(1),
                Step::Stretch(640.0, 480.0, 160),
                Step::Mini,
                Step::Quit,
            ]
        );
        assert_eq!(parse(&[]), Ok((Setup::default(), Vec::new())));
    }

    #[test]
    fn anything_unreadable_is_refused() {
        for bad in [
            "jump",
            "move:1",
            "move:1,2,3",
            "move:a,b",
            "wait:soon",
            "use:0",
            "quit:now",
            "at:1,2,3",
        ] {
            assert!(parse(&["wait:10", bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_glide_ends_exactly_where_it_was_told_to() {
        let hops = in_between((0.0, 0.0), (100.0, 37.0), 160);
        assert_eq!(hops.len(), 10);
        assert_eq!(hops.last(), Some(&(100.0, 37.0)));
        assert_eq!(hops[0], (10.0, 4.0));
        // 时间短到不够一步，也至少走一步，而且一步到位。
        assert_eq!(in_between((5.0, 5.0), (9.0, 9.0), 1), [(9.0, 9.0)]);
    }
}
