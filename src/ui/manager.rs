//! 管理界面：一个窗口，左边是 profile 列表，右边是选中那个的详情和操作。界面上的字都是英文。
//!
//! 这里只管“画成什么样、点了什么”。列表里的东西每半秒从磁盘和进程表现读一次；
//! 改外观设置是直接写那个小文件（正在运行的 profile 自己会发现）；
//! 建、删、启动这三件要动副本和进程的事，交给旁边的命令行程序去做，逻辑只有那一份。
//!
//! 详情里的字是自己画的（一个视图）；能点的东西——列表里的每一行、每个色块、开关、按钮——都是真的控件，
//! 所以键盘走得到、读屏念得出。画出来的字另外报给辅助功能一份。窗口大小固定，所以位置都是写死的数；
//! profile 多了，列表自己能滚。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSButton, NSColor,
    NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSResponder,
    NSRunningApplication, NSScrollView, NSSlider, NSTextField, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowStyleMask,
    NSWindowTitleVisibility,
};
use objc2_foundation::{NSRect, NSSize, NSString};

use super::glow::{GlowButton, Kind};
use super::theme::{self, Access, Theme, Weight, middle, rect};
use crate::bundle::Bundle;
use crate::look::{self, Look, PALETTE, Shortcut};
use crate::manager::CLI;
use crate::procs;
use crate::profile::{self, NameError, Places, Profile};
use crate::tools;
use crate::usage::Usage;
use crate::wrapper;

const WIDTH: f64 = 860.0;
const HEIGHT: f64 = 640.0;
/// 左边列表那一栏的宽度。
const SIDE: f64 = 220.0;
/// 右边详情的左右边界。
const LEFT: f64 = SIDE + 40.0;
const RIGHT: f64 = WIDTH - 40.0;
/// 列表的第一行从哪开始。上面留给标题栏（标题栏是透明的，窗口内容一直铺到顶）和“Profiles”这个小标题。
const ROW_TOP: f64 = 80.0;
const ROW_STEP: f64 = 40.0;
/// 列表到哪为止（下面是版本号，和点开才有的半透明程度滑块）。行多了在这块地方里滚。
const LIST_BOTTOM: f64 = HEIGHT - 74.0;
// 不滚也放得下十行。
const _: () = assert!(LIST_BOTTOM - (ROW_TOP - 4.0) >= 10.0 * ROW_STEP);
/// 键盘上的上、下方向键。
const KEY_DOWN: u16 = 125;
const KEY_UP: u16 = 126;
const KEY_ESCAPE: u16 = 53;
/// 详情是一行一行的，行与行之间一道细线，没有框。从哪开始、每行多高、一共几行。
const INFO_TOP: f64 = 150.0;
const INFO_STEP: f64 = 40.0;
const INFO_LINES: usize = 9;
/// 各是第几行。
const LINE_COLOR: usize = 0;
const LINE_SHOW: usize = 1;
const LINE_FIVE_HOUR: usize = 2;
const LINE_WEEKLY: usize = 3;
const LINE_FOLDER: usize = 5;
const LINE_SHORTCUT: usize = 7;
/// 用量那两行的进度条有多长。
const METER: f64 = 150.0;
/// 最底下那一排按钮的位置。
const BAR_Y: f64 = HEIGHT - 70.0;
const VALUE: f64 = LEFT + 150.0;
const SWATCH: f64 = 20.0;
const SWATCH_STEP: f64 = 31.0;
/// 大小多久重数一次。
const SIZE_SECS: u64 = 120;
/// 多久重读一次磁盘和进程表、看一次交出去的命令做完没有。
const TICK_SECS: f64 = 0.5;

/// 测试用：照着这串步骤自己点，一秒一步，用逗号隔开：
/// `select:<名字>`、`primary`、`border`、`label`、`menu`、`color:<第几个>`、`create:<名字>`、`delete`（连数据一起删，不问）、`wait`（空一步）。
const ENV_SCRIPT: &str = "CLAUDE_PROFILES_MANAGER_SCRIPT";
/// 测试用：过这么多秒自己退出。
const ENV_SECS: &str = "CLAUDE_PROFILES_MANAGER_SECS";

/// 列表里的一个 profile。
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    name: String,
    look: Look,
    running: Option<i32>,
    /// 副本的版本，已经写成给人看的样子。
    version: String,
    folder: PathBuf,
    /// Claude 自己记下的用量，最新的一条。没登录过就没有。
    usage: Option<Usage>,
    /// “占了多少地方、哪天建的”，已经写成给人看的样子。只给选中的那个算。
    size: String,
}

/// 窗口里现在该画的全部东西。
#[derive(Debug, Clone, PartialEq, Default)]
struct Model {
    entries: Vec<Entry>,
    selected: usize,
    /// 正在做的事（“Creating…”），没有就是空的。
    note: String,
    /// 表面那层颜色有多不透明。
    opacity: f64,
    /// 正在等人按下要当快捷键的那组键。
    recording: bool,
}

/// 人做了什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    /// 点了列表里的第几行。
    Row(usize),
    /// 按了上（-1）、下（1）方向键：选上一个、下一个。
    Step(isize),
    /// 点了第几个颜色。
    Color(usize),
    /// 大按钮：启动，或者切到前台。
    Primary,
    Reveal,
    Border,
    Label,
    Menu,
    Delete,
    /// 请选中的那个 profile 的 Claude 退出。
    Quit,
    Create,
    /// 点了快捷键那一行的链接：开始录、取消录，或者清掉已有的。
    Record,
    /// 录的时候按下了一组键。按的是 Esc 就是 `None`：不录了。
    Keys(Option<Shortcut>),
    /// 点了“Translucency”：把滑块亮出来，或者收回去。
    Tune,
    /// 拖了半透明程度的滑块。
    Opacity,
}

/// 第几行在列表（能滚的那块内容）里的位置。
fn row_rect(index: usize) -> NSRect {
    rect(
        10.0,
        4.0 + (index as f64) * ROW_STEP,
        SIDE - 20.0,
        ROW_STEP - 4.0,
    )
}

/// 第几行的上沿。
fn info_y(line: usize) -> f64 {
    INFO_TOP + (line as f64) * INFO_STEP
}

fn swatch_rect(index: usize) -> NSRect {
    rect(
        VALUE + (index as f64) * SWATCH_STEP,
        info_y(LINE_COLOR) + (INFO_STEP - SWATCH) / 2.0,
        SWATCH,
        SWATCH,
    )
}

/// 从第 `selected` 个往上（`step` 为负）或往下走一步，到头就停住。一个都没有就没得选。
fn stepped(selected: usize, step: isize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(selected.saturating_add_signed(step).min(last))
}

/// 状态那一行怎么写。
fn status_text(running: Option<i32>) -> String {
    match running {
        Some(pid) => format!("Running  ·  pid {pid}"),
        None => "Not running".to_owned(),
    }
}

/// 用量那一行右边的字：百分之几，是多久以前的数。
fn usage_text(percent: Option<u8>, usage: Option<Usage>, now_ms: u64) -> String {
    match (percent, usage) {
        (Some(percent), Some(usage)) => {
            format!(
                "{percent}%  ·  as of {}",
                crate::usage::ago(now_ms, usage.at_ms)
            )
        }
        _ => "No data yet".to_owned(),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// 详情里那几行的标签和值。
/// 快捷键那一行写什么。
fn shortcut_text(shortcut: Option<Shortcut>, recording: bool) -> String {
    match (recording, shortcut) {
        (true, _) => "Press the keys now  ·  Esc cancels".to_owned(),
        (false, Some(keys)) => format!("{}  ·  brings it to the front", keys.symbols()),
        (false, None) => "None".to_owned(),
    }
}

/// 快捷键那一行右边的链接叫什么。
fn record_title(shortcut: Option<Shortcut>, recording: bool) -> &'static str {
    match (recording, shortcut) {
        (true, _) => "Cancel",
        (false, Some(_)) => "Clear",
        (false, None) => "Record…",
    }
}

/// 一次按键算不算一组快捷键：是哪个键，带着哪几个修饰键。
fn keys_of(code: u16, flags: NSEventModifierFlags) -> Shortcut {
    Shortcut {
        code,
        command: flags.contains(NSEventModifierFlags::Command),
        control: flags.contains(NSEventModifierFlags::Control),
        option: flags.contains(NSEventModifierFlags::Option),
        shift: flags.contains(NSEventModifierFlags::Shift),
    }
}

fn info_lines(entry: &Entry, recording: bool) -> [(&'static str, String); INFO_LINES] {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let now = now_ms();
    let usage = entry.usage;
    [
        ("Color", String::new()),
        ("Show", String::new()),
        (
            "5-hour limit",
            usage_text(usage.and_then(|usage| usage.five_hour), usage, now),
        ),
        (
            "Weekly limit",
            usage_text(usage.and_then(|usage| usage.weekly), usage, now),
        ),
        ("Claude", entry.version.clone()),
        (
            "Data folder",
            middle(&homely(&entry.folder, home.as_deref()), 34),
        ),
        ("Size", entry.size.clone()),
        ("Shortcut", shortcut_text(entry.look.shortcut, recording)),
        (
            "Claude Code",
            "Shared with your regular Claude Code".to_owned(),
        ),
    ]
}

/// 用量那两行里，进度条要画多满（0 到 1）。没有数就不画。
fn meter(entry: &Entry, line: usize) -> Option<f64> {
    let usage = entry.usage?;
    let percent = match line {
        LINE_FIVE_HOUR => usage.five_hour,
        LINE_WEEKLY => usage.weekly,
        _ => None,
    }?;
    Some(f64::from(percent) / 100.0)
}

const EMPTY_TITLE: &str = "No profiles yet";
const EMPTY_LINES: [&str; 2] = [
    "Make one for each Claude account you use.",
    "Each gets its own sign-in, its own Dock icon and its own window color.",
];

/// 画在窗口里的字，连同各自的位置：读屏的人靠这份才念得到它们。
fn spoken(model: &Model) -> Vec<(String, NSRect)> {
    let mut said = vec![
        (
            "Profiles".to_owned(),
            rect(22.0, ROW_TOP - 30.0, 120.0, 18.0),
        ),
        (
            format!("Version {}", env!("CARGO_PKG_VERSION")),
            rect(22.0, HEIGHT - 34.0, 80.0, 16.0),
        ),
    ];
    let wide = RIGHT - LEFT;
    let Some(entry) = model.entries.get(model.selected) else {
        said.push((EMPTY_TITLE.to_owned(), rect(LEFT, 226.0, wide, 38.0)));
        for (index, line) in EMPTY_LINES.iter().enumerate() {
            said.push((
                (*line).to_owned(),
                rect(LEFT, 274.0 + (index as f64) * 21.0, wide, 20.0),
            ));
        }
        if !model.note.is_empty() {
            said.push((model.note.clone(), rect(LEFT, BAR_Y - 28.0, wide, 18.0)));
        }
        return said;
    };
    said.push((
        entry.name.clone(),
        rect(LEFT + 70.0, 60.0, wide - 200.0, 38.0),
    ));
    said.push((
        status_text(entry.running).replace("  ·  ", ", "),
        rect(LEFT + 70.0, 98.0, wide - 70.0, 18.0),
    ));
    for (index, (label, value)) in info_lines(entry, model.recording).iter().enumerate() {
        let text = if value.is_empty() {
            (*label).to_owned()
        } else if index == LINE_FOLDER {
            // 数据目录念全的，不念中间省掉的那种。
            format!("{label}: {}", entry.folder.display())
        } else {
            format!("{label}: {}", value.replace("  ·  ", ", "))
        };
        let width = if value.is_empty() { 120.0 } else { wide };
        said.push((text, rect(LEFT, info_y(index) + 10.0, width, 22.0)));
    }
    if !model.note.is_empty() {
        said.push((model.note.clone(), rect(LEFT, BAR_Y - 28.0, wide, 18.0)));
    }
    said
}

/// 路径里的家目录写成 `~`。
fn homely(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// 名字不能用的原因，英文。
fn name_problem(error: NameError) -> String {
    match error {
        NameError::Empty => "Type a name first.".to_owned(),
        NameError::TooLong => "That name is too long.".to_owned(),
        NameError::BadChar(c) => format!("A name can't contain {c:?}."),
        NameError::BadEdge => {
            "A name can't start with a dot or a space, or end with a space.".to_owned()
        }
        NameError::Reserved => {
            "“Claude” is taken by the original app. Pick another name.".to_owned()
        }
    }
}

/// 副本的版本怎么写。原版更新了的话，说明重开之后会变成哪个。
fn version_text(copy: &Bundle, original: &Bundle) -> String {
    match (copy, original) {
        (Bundle::Present(copy), Bundle::Present(original)) if copy < original => {
            format!("{copy}  →  {original} the next time it opens")
        }
        (Bundle::Present(copy), _) => copy.to_string(),
        (Bundle::Missing, _) => "No copy yet — it is cloned when the profile opens".to_owned(),
        (Bundle::Unreadable, _) => "Unknown".to_owned(),
    }
}

/// 现读一遍：有哪些 profile、各自什么样、在不在运行。
fn read_entries(places: &Places) -> Vec<Entry> {
    let running = procs::claude_mains();
    let original = Bundle::read(&places.original);
    wrapper::names(places)
        .into_iter()
        .filter_map(|name| {
            let profile = Profile::new(&places.root, &name).ok()?;
            let folder = profile.data_dir();
            Some(Entry {
                look: look::load(&profile),
                running: running
                    .iter()
                    .find(|main| main.uses(&folder))
                    .map(|main| main.pid),
                version: version_text(&Bundle::read(&profile.copy_path()), &original),
                usage: crate::usage::read(&folder),
                size: String::new(),
                folder,
                name,
            })
        })
        .collect()
}

/// 数完了的一条：哪个 profile、多少字节。
type Counted = (String, u64);

/// 一个数据目录的大小：数出来没有、是不是正在数、上次是什么时候开始数的。
struct Sized {
    bytes: Option<u64>,
    counting: bool,
    asked: Option<Instant>,
}

impl Sized {
    fn new() -> Self {
        Self {
            bytes: None,
            counting: false,
            asked: None,
        }
    }
}

/// 人做了什么要告诉谁。窗口和控件先建，管它们的那个对象后建，所以先留一个空位。
type Slot = Rc<RefCell<Option<Rc<Manager>>>>;

fn send(slot: &Slot, act: Act) {
    // 先把它拿出来再调：处理的过程中可能又要用到这个空位。
    let manager = slot.borrow().clone();
    if let Some(manager) = manager {
        manager.act(act);
    }
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只是把坐标原点放到左上角，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FlippedIvars]
    struct Flipped;

    impl Flipped {
        // 选中的那一行底下垫的那块底色画在这里，不画在行上：换一行选的时候它是滑过去的。
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let ivars = self.ivars();
            if !ivars.shown.get() {
                return;
            }
            let mut slab = row_rect(0);
            slab.origin.y = ivars.mark.value();
            Theme::of(self, 1.0).selected().setFill();
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(slab, 9.0, 9.0).fill();
        }

        // 列表从上往下排，滚动视图也就从顶上开始显示。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

/// 选中的底色滑到新的一行用多久。
const MARK_SECS: f64 = 0.24;

struct FlippedIvars {
    /// 选中的底色现在的上沿。
    mark: theme::Tween,
    /// 有没有选中的行。
    shown: Cell<bool>,
    ticking: Cell<bool>,
}

impl Flipped {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FlippedIvars {
            mark: theme::Tween::new(0.0, MARK_SECS),
            shown: Cell::new(false),
            ticking: Cell::new(false),
        });
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 选中的是第几行。头一回直接到位，之后换了就滑过去。
    fn select(&self, index: Option<usize>) {
        let ivars = self.ivars();
        let Some(index) = index else {
            if ivars.shown.replace(false) {
                self.setNeedsDisplay(true);
            }
            return;
        };
        let y = row_rect(index).origin.y;
        if !ivars.shown.replace(true) {
            ivars.mark.snap(y);
            self.setNeedsDisplay(true);
        } else if ivars.mark.aim(y, Access::now().still) {
            self.setNeedsDisplay(true);
            if !ivars.ticking.replace(true) {
                self.tick();
            }
        }
    }

    fn tick(&self) {
        self.setNeedsDisplay(true);
        if !self.ivars().mark.moving() {
            self.ivars().ticking.set(false);
            return;
        }
        let me = objc2::Message::retain(self);
        let _ = super::after(1.0 / 60.0, move || me.tick());
    }
}

struct CanvasIvars {
    model: RefCell<Model>,
    slot: Slot,
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只多了画图和收鼠标点击的方法，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CanvasIvars]
    struct Canvas;

    impl Canvas {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        // 原点在左上角、y 往下长：从上往下排东西好算。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // 键盘焦点平时就在它身上：上、下方向键换选中的 profile。
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 焦点在列表的某一行上时，那一行不认识的键也会顺着传到这里。
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.capture(event) {
                return;
            }
            let step = match event.keyCode() {
                KEY_UP => -1,
                KEY_DOWN => 1,
                // SAFETY: 转给父类的同名方法，参数是同一个事件对象。
                _ => return unsafe { msg_send![super(self), keyDown: event] },
            };
            send(&self.ivars().slot, Act::Step(step));
        }

        // 带 ⌘ 的组合键先走这条路（去找菜单里对得上的那一项）。录的时候在这儿截下来，
        // 不然想录 ⌘N 就成了新建 profile。
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // SAFETY: 转给父类的同名方法，参数是同一个事件对象。
            self.capture(event) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl Canvas {
    fn new(mtm: MainThreadMarker, slot: Slot) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CanvasIvars {
            model: RefCell::new(Model::default()),
            slot,
        });
        let frame = rect(0.0, 0.0, WIDTH, HEIGHT);
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 正在录快捷键的话，这次按键归它：Esc 是不录了，能用的一组键就交上去，
    /// 不能用的（光一个字母、不认识的键）当没按，接着等。不在录就不管，返回 `false`。
    fn capture(&self, event: &NSEvent) -> bool {
        if !self.ivars().model.borrow().recording {
            return false;
        }
        let keys = keys_of(event.keyCode(), event.modifierFlags());
        if keys.code == KEY_ESCAPE {
            send(&self.ivars().slot, Act::Keys(None));
        } else if keys.usable() {
            send(&self.ivars().slot, Act::Keys(Some(keys)));
        }
        true
    }

    /// 换成新的内容。没变就不重画。
    fn show(&self, model: Model) {
        if *self.ivars().model.borrow() == model {
            return;
        }
        // 画出来的字另外报给辅助功能一份，排在真的控件后面。
        super::ax::describe(self, &spoken(&model), true);
        *self.ivars().model.borrow_mut() = model;
        self.setNeedsDisplay(true);
    }

    fn draw(&self) {
        let model = self.ivars().model.borrow();
        let theme = Theme::of(self, model.opacity);
        let body = |size: f64, weight: Weight| theme::font(size, weight, false);

        theme.surface().setFill();
        NSBezierPath::fillRect(rect(SIDE, 0.0, WIDTH - SIDE, HEIGHT));
        theme.sidebar().setFill();
        NSBezierPath::fillRect(rect(0.0, 0.0, SIDE, HEIGHT));
        theme.hairline().setFill();
        NSBezierPath::fillRect(rect(SIDE, 0.0, 1.0, HEIGHT));

        theme::write(
            "Profiles",
            22.0,
            ROW_TOP - 30.0,
            &body(12.0, Weight::Medium),
            &theme.secondary(),
        );
        theme::write(
            &format!("v{}", env!("CARGO_PKG_VERSION")),
            22.0,
            HEIGHT - 33.0,
            &body(11.5, Weight::Regular),
            &theme.tertiary(),
        );

        let Some(entry) = model.entries.get(model.selected) else {
            theme::avatar(rect(LEFT, 150.0, 52.0, 52.0), theme::ACCENT, "", true);
            theme::write(
                EMPTY_TITLE,
                LEFT,
                226.0,
                &theme::font(30.0, Weight::Semibold, true),
                &theme.text(),
            );
            for (index, text) in EMPTY_LINES.iter().enumerate() {
                theme::write(
                    text,
                    LEFT,
                    274.0 + (index as f64) * 21.0,
                    &body(13.5, Weight::Regular),
                    &theme.secondary(),
                );
            }
            theme::write(
                &model.note,
                LEFT,
                BAR_Y - 28.0,
                &body(12.0, Weight::Regular),
                &theme.secondary(),
            );
            return;
        };

        // 头：头像、衬线体的名字，底下一行小字说在不在运行。
        theme::avatar(
            rect(LEFT, 62.0, 52.0, 52.0),
            entry.look.color,
            &entry.name,
            true,
        );
        theme::write(
            &middle(&entry.name, 24),
            LEFT + 70.0,
            58.0,
            &theme::font(30.0, Weight::Semibold, true),
            &theme.text(),
        );
        if entry.running.is_some() {
            theme::solid(theme::LIVE, 1.0).setFill();
        } else {
            theme.tertiary().setFill();
        }
        NSBezierPath::bezierPathWithOvalInRect(rect(LEFT + 71.0, 103.5, 7.0, 7.0)).fill();
        theme::write(
            &status_text(entry.running),
            LEFT + 85.0,
            98.5,
            &body(12.5, Weight::Regular),
            &theme.secondary(),
        );

        // 一行一行的设置和信息：没有框，行与行之间一道细线。
        theme.hairline().setFill();
        for line in 0..=INFO_LINES {
            NSBezierPath::fillRect(rect(LEFT, info_y(line), RIGHT - LEFT, 1.0));
        }
        for (index, (label, value)) in info_lines(entry, model.recording).iter().enumerate() {
            let y = info_y(index);
            theme::write(
                label,
                LEFT,
                y + 11.5,
                &body(13.0, Weight::Regular),
                &theme.secondary(),
            );
            let mut x = VALUE;
            if matches!(index, LINE_FIVE_HOUR | LINE_WEEKLY) {
                // 用量：一道细细的进度条，快用完了变成提醒的颜色。
                if let Some(full) = meter(entry, index) {
                    let track = rect(VALUE, y + 18.0, METER, 4.0);
                    theme.track().setFill();
                    NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(track, 2.0, 2.0).fill();
                    if full > 0.0 {
                        if full >= 0.9 {
                            theme::solid(theme::WARN, 1.0).setFill();
                        } else {
                            theme.text().setFill();
                        }
                        let filled = rect(VALUE, y + 18.0, (METER * full).max(4.0), 4.0);
                        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(filled, 2.0, 2.0)
                            .fill();
                    }
                    x = VALUE + METER + 16.0;
                }
            }
            theme::write(
                value,
                x,
                y + 11.5,
                &body(13.0, Weight::Regular),
                &theme.text(),
            );
        }
        theme::write(
            &model.note,
            LEFT,
            BAR_Y - 28.0,
            &body(12.0, Weight::Regular),
            &theme.secondary(),
        );
    }
}

struct HandlerIvars {
    slot: Slot,
}

define_class!(
    // SAFETY: NSObject 可以被子类化；这个类只多了几个方法，不实现 `Drop`。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HandlerIvars]
    struct Handler;

    impl Handler {
        #[unsafe(method(primary:))]
        fn primary(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Primary);
        }

        #[unsafe(method(opacity:))]
        fn opacity(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Opacity);
        }

        #[unsafe(method(record:))]
        fn record(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Record);
        }

        #[unsafe(method(tune:))]
        fn tune(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Tune);
        }

        #[unsafe(method(reveal:))]
        fn reveal(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Reveal);
        }

        #[unsafe(method(border:))]
        fn border(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Border);
        }

        #[unsafe(method(label:))]
        fn label(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Label);
        }

        #[unsafe(method(menu:))]
        fn menu(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Menu);
        }

        #[unsafe(method(remove:))]
        fn remove(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Delete);
        }

        #[unsafe(method(create:))]
        fn create(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Create);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Quit);
        }

        // 列表里的行和色块：是第几个，记在控件的 tag 里。
        #[unsafe(method(row:))]
        fn row(&self, sender: Option<&AnyObject>) {
            if let Some(index) = tag_of(sender) {
                send(&self.ivars().slot, Act::Row(index));
            }
        }

        #[unsafe(method(color:))]
        fn color(&self, sender: Option<&AnyObject>) {
            if let Some(index) = tag_of(sender) {
                send(&self.ivars().slot, Act::Color(index));
            }
        }
    }
);

/// 发动作的那个控件的 tag。
fn tag_of(sender: Option<&AnyObject>) -> Option<usize> {
    let control = sender?.downcast_ref::<NSButton>()?;
    usize::try_from(control.tag()).ok()
}

impl Handler {
    fn new(mtm: MainThreadMarker, slot: Slot) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars { slot });
        // SAFETY: `init` 是 NSObject 的指定初始化方法。
        unsafe { msg_send![super(this), init] }
    }
}

/// 交给命令行去做、还没做完的一件事。
struct Job {
    child: Child,
    /// 做的是什么，出错时写在提示框的标题里。
    what: String,
    /// 命令行说的话记在这个文件里。
    output: PathBuf,
    /// 做成之后选中哪个 profile。
    select: Option<String>,
}

struct Manager {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    window: Retained<NSWindow>,
    canvas: Retained<Canvas>,
    /// 控件的动作发给它。留着它，它才活着。
    handler: Retained<Handler>,
    /// 列表那块能滚的地方，和滚在里面的内容。
    scroll: Retained<NSScrollView>,
    list: Retained<Flipped>,
    /// 列表里现有的行，一个 profile 一个。
    rows: RefCell<Vec<Retained<GlowButton>>>,
    swatches: Vec<Retained<GlowButton>>,
    /// 菜单栏“Profile”菜单里的三项：没有选中的 profile 时是灰的。
    items: Vec<Retained<NSMenuItem>>,
    /// 上次把列表滚到了谁那里。选中的换了人才再滚，免得和用户自己滚的打架。
    shown: RefCell<Option<String>>,
    primary: Retained<GlowButton>,
    reveal: Retained<GlowButton>,
    record: Retained<GlowButton>,
    /// 正在等人按下要当快捷键的那组键。
    recording: Cell<bool>,
    border: Retained<GlowButton>,
    label: Retained<GlowButton>,
    menu: Retained<GlowButton>,
    delete: Retained<GlowButton>,
    quit: Retained<GlowButton>,
    create: Retained<GlowButton>,
    /// “Translucency”这个链接，和点了它才亮出来的滑块。
    tune: Retained<GlowButton>,
    slider: Retained<NSSlider>,
    /// 表面那层颜色有多不透明。
    opacity: Cell<f64>,
    /// 各个数据目录占了多少地方：在别的线程上数，数完从这条通道送回来。
    sizes: RefCell<HashMap<String, Sized>>,
    counted: (Sender<Counted>, Receiver<Counted>),
    places: Places,
    /// 旁边的命令行程序。找不到的话，只能看和改外观。
    cli: Option<PathBuf>,
    /// 选中的是哪个名字。按名字记：列表变了也跟得住。
    selected: RefCell<Option<String>>,
    job: RefCell<Option<Job>>,
    /// 探测用：不读磁盘，就显示这几个。
    sample: Option<Vec<Entry>>,
}

impl Manager {
    fn build(
        mtm: MainThreadMarker,
        app: Retained<NSApplication>,
        places: Places,
        sample: Option<Vec<Entry>>,
    ) -> Rc<Self> {
        let slot: Slot = Rc::new(RefCell::new(None));
        // 内容一直铺到窗口顶上，标题栏是透明的、不写标题：红绿灯直接浮在侧栏上。
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::FullSizeContentView;
        let whole = rect(0.0, 0.0, WIDTH, HEIGHT);
        // SAFETY: 在主线程上（有 `mtm`），参数都是普通的值。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                whole,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: 窗口由这个结构留着，不要它被关掉时自己释放。
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Claude Profiles"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        // 窗口本身是透明的：底下垫系统的毛玻璃，上面那层颜色有多透由用户调。
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        let glass: Retained<NSVisualEffectView> =
            unsafe { msg_send![NSVisualEffectView::alloc(mtm), initWithFrame: whole] };
        glass.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
        glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        glass.setState(NSVisualEffectState::Active);
        window.setContentView(Some(&glass));
        let canvas = Canvas::new(mtm, slot.clone());
        canvas.setFrame(glass.bounds());
        canvas.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        glass.addSubview(&canvas);
        window.setInitialFirstResponder(Some(&canvas));
        window.center();

        // 列表：一块能滚的地方，行是放在里面的按钮。平时看不见滚动条，行多了才有。
        let list_frame = rect(0.0, ROW_TOP - 4.0, SIDE, LIST_BOTTOM - (ROW_TOP - 4.0));
        let scroll = NSScrollView::initWithFrame(mtm.alloc(), list_frame);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        let list = Flipped::new(mtm, rect(0.0, 0.0, SIDE, 0.0));
        scroll.setDocumentView(Some(&list));
        canvas.addSubview(&scroll);

        let handler = Handler::new(mtm, slot.clone());
        let target: &AnyObject = &handler;
        let button = |title: &str, kind: Kind, action: Sel, frame: NSRect| {
            let button = GlowButton::new(mtm, title, kind, frame, target, action);
            canvas.addSubview(&button);
            button
        };
        let switch = |title: &str, action: Sel, x: f64, width: f64| {
            button(
                title,
                Kind::Switch,
                action,
                rect(x, info_y(LINE_SHOW) + 5.0, width, 30.0),
            )
        };
        let primary = button(
            "Open",
            Kind::Primary,
            sel!(primary:),
            rect(LEFT, BAR_Y, 150.0, 34.0),
        );
        // 回车键对应它。
        primary.setKeyEquivalent(&NSString::from_str("\r"));
        // 文字链接有多宽，就占多宽，靠右对齐。
        let link = |title: &str, action: Sel, right: f64, y: f64| {
            let wide = theme::measure(title, &theme::font(12.5, Weight::Medium, false)).width + 1.0;
            button(title, Kind::Link, action, rect(right - wide, y, wide, 22.0))
        };
        let reveal = link(
            "Show in Finder",
            sel!(reveal:),
            RIGHT,
            info_y(LINE_FOLDER) + 9.0,
        );
        let record = link(
            record_title(None, false),
            sel!(record:),
            RIGHT,
            info_y(LINE_SHORTCUT) + 9.0,
        );
        record.setToolTip(Some(&NSString::from_str(
            "A key combination that brings this profile's Claude to the front from anywhere. Works while it is running.",
        )));
        let border = switch("Border", sel!(border:), VALUE, 100.0);
        let label = switch("Label", sel!(label:), VALUE + 108.0, 96.0);
        let menu = switch("Menu bar", sel!(menu:), VALUE + 204.0, 120.0);
        let delete = button(
            "Delete…",
            Kind::Plain,
            sel!(remove:),
            rect(RIGHT - 62.0, BAR_Y, 62.0, 34.0),
        );
        // 只在它运行着的时候出现：请它的 Claude 退出。
        let quit = button(
            "Quit",
            Kind::Quiet,
            sel!(quit:),
            rect(LEFT + 160.0, BAR_Y, 76.0, 34.0),
        );
        let create = button(
            "New Profile",
            Kind::Quiet,
            sel!(create:),
            rect(RIGHT - 112.0, 14.0, 112.0, 28.0),
        );
        create.setToolTip(Some(&NSString::from_str("⌘N")));
        let tune = link("Translucency", sel!(tune:), SIDE - 22.0, HEIGHT - 37.0);
        let swatches: Vec<Retained<GlowButton>> = PALETTE
            .iter()
            .enumerate()
            .map(|(index, (name, color))| {
                let swatch = button(name, Kind::Swatch, sel!(color:), swatch_rect(index));
                swatch.setTag(index as isize);
                swatch.set_tint(*color);
                swatch.describe(&format!("{name} color"));
                swatch
            })
            .collect();
        let opacity = if sample.is_some() {
            theme::DEFAULT_OPACITY
        } else {
            theme::load_opacity(&places.root)
        };
        // SAFETY: 目标对象由这个结构留着，和滑块活得一样久；它实现了这个选择器，参数是一个对象。
        let slider = unsafe {
            NSSlider::sliderWithValue_minValue_maxValue_target_action(
                opacity,
                theme::MIN_OPACITY,
                theme::MAX_OPACITY,
                Some(target),
                Some(sel!(opacity:)),
                mtm,
            )
        };
        slider.setFrame(rect(20.0, HEIGHT - 66.0, SIDE - 40.0, 20.0));
        // 平时收着：点了“Translucency”才出来。
        slider.setHidden(true);
        // 读屏念它的名字。控件的辅助功能是它里面那个 cell 在答，所以设在 cell 上。
        if let Some(cell) = slider.cell() {
            // SAFETY: `setAccessibilityLabel:` 收一个字符串，会自己拷一份。
            unsafe {
                let _: () =
                    msg_send![&*cell, setAccessibilityLabel: &*NSString::from_str("Translucency")];
            }
        }
        canvas.addSubview(&slider);

        let (bar, windows, items) = main_menu(mtm, target);
        app.setMainMenu(Some(&bar));
        app.setWindowsMenu(Some(&windows));

        let cli = std::env::current_exe()
            .ok()
            .map(|me| me.with_file_name(CLI))
            .filter(|cli| cli.is_file());
        let manager = Rc::new(Self {
            mtm,
            app,
            window,
            canvas,
            handler,
            scroll,
            list,
            rows: RefCell::new(Vec::new()),
            swatches,
            items,
            shown: RefCell::new(None),
            primary,
            reveal,
            record,
            recording: Cell::new(false),
            border,
            label,
            menu,
            delete,
            quit,
            create,
            tune,
            slider,
            opacity: Cell::new(opacity),
            sizes: RefCell::new(HashMap::new()),
            counted: std::sync::mpsc::channel(),
            places,
            cli,
            selected: RefCell::new(None),
            job: RefCell::new(None),
            sample,
        });
        *slot.borrow_mut() = Some(manager.clone());
        manager.refresh();
        manager
    }

    fn entries(&self) -> Vec<Entry> {
        match &self.sample {
            Some(sample) => sample.clone(),
            None => read_entries(&self.places),
        }
    }

    /// 选中的那个 profile 现在的样子。
    fn current(&self) -> Option<Entry> {
        let selected = self.selected.borrow().clone()?;
        self.entries()
            .into_iter()
            .find(|entry| entry.name == selected)
    }

    /// 重读一遍，让窗口和控件对上现在的情况。
    fn refresh(&self) {
        let entries = self.entries();
        let wanted = self.selected.borrow().clone();
        let selected = wanted
            .and_then(|name| entries.iter().position(|entry| entry.name == name))
            .unwrap_or(0);
        *self.selected.borrow_mut() = entries.get(selected).map(|entry| entry.name.clone());
        let note = self
            .job
            .borrow()
            .as_ref()
            .map(|job| job.what.clone())
            .unwrap_or_default();
        let busy = !note.is_empty();
        let mut entries = entries;
        if let Some(entry) = entries.get_mut(selected) {
            entry.size = self.size_text(entry);
        }
        let entry = entries.get(selected).cloned();
        // 没有选中的了就没得录。
        if entry.is_none() {
            self.recording.set(false);
        }
        let recording = self.recording.get();
        self.sync_rows(&entries, selected);
        self.canvas.show(Model {
            entries,
            selected,
            note,
            opacity: self.opacity.get(),
            recording,
        });
        // 快捷键那一行的链接：叫什么跟着状态走，字有多宽就占多宽，靠右。
        let title = record_title(
            entry.as_ref().and_then(|entry| entry.look.shortcut),
            recording,
        );
        if self.record.title().to_string() != title {
            self.record.set_name(title);
            let wide = theme::measure(title, &theme::font(12.5, Weight::Medium, false)).width + 1.0;
            self.record
                .place(rect(RIGHT - wide, info_y(LINE_SHORTCUT) + 9.0, wide, 22.0));
        }

        // 系统要求降低透明度的时候，这个滑块调了也没用：灰掉，并说明为什么。
        let access = Access::now();
        let adjustable = !(access.opaque || access.contrast);
        if self.slider.isEnabled() != adjustable {
            self.slider.setEnabled(adjustable);
            self.tune.setEnabled(adjustable);
            let why = (!adjustable).then(|| {
                NSString::from_str(
                    "Reduce Transparency or Increase Contrast is on in System Settings › Accessibility › Display.",
                )
            });
            self.slider.setToolTip(why.as_deref());
        }

        for button in [
            &self.primary,
            &self.reveal,
            &self.record,
            &self.border,
            &self.label,
            &self.menu,
            &self.delete,
        ]
        .into_iter()
        .chain(&self.swatches)
        {
            if button.isHidden() != entry.is_none() {
                button.setHidden(entry.is_none());
            }
        }
        // “退出”只在它运行着的时候有。
        let idle = !entry.as_ref().is_some_and(|entry| entry.running.is_some());
        if self.quit.isHidden() != idle {
            self.quit.setHidden(idle);
        }
        if self.create.isEnabled() == busy {
            self.create.setEnabled(!busy);
        }
        let title = match &entry {
            Some(entry) if entry.running.is_some() => "Bring to Front",
            _ => "Open",
        };
        // 菜单栏里的那三项跟着走：Open、Show in Finder、Delete…。
        for (index, item) in self.items.iter().enumerate() {
            let usable = match index {
                0 | 2 => entry.is_some() && !busy,
                _ => entry.is_some(),
            };
            item.setEnabled(usable);
            if index == 0 {
                item.setTitle(&NSString::from_str(title));
            }
        }
        if let Some(entry) = entry {
            self.primary.set_name(title);
            // 滑块填上的那一段也跟着这个 profile 的颜色走，不用系统的蓝。
            self.slider
                .setTrackFillColor(Some(&theme::solid(entry.look.color, 1.0)));
            for button in [&self.primary, &self.border, &self.label, &self.menu] {
                button.set_tint(entry.look.color);
            }
            for button in [&self.primary, &self.delete] {
                if button.isEnabled() == busy {
                    button.setEnabled(!busy);
                    NSView::setNeedsDisplay(button, true);
                }
            }
            self.border.set_on(entry.look.border);
            self.label.set_on(entry.look.label);
            self.menu.set_on(entry.look.menu);
            for (swatch, (_, color)) in self.swatches.iter().zip(PALETTE.iter()) {
                swatch.set_on(*color == entry.look.color);
            }
        }
    }

    /// 让列表里的行和现有的 profile 对上：多了的拿掉，少了的补上，再各自换上名字、颜色、状态。
    fn sync_rows(&self, entries: &[Entry], selected: usize) {
        let mut rows = self.rows.borrow_mut();
        while rows.len() > entries.len() {
            if let Some(row) = rows.pop() {
                row.removeFromSuperview();
            }
        }
        let target: &AnyObject = &self.handler;
        while rows.len() < entries.len() {
            let index = rows.len();
            let row = GlowButton::new(self.mtm, "", Kind::Row, row_rect(index), target, sel!(row:));
            row.setTag(index as isize);
            self.list.addSubview(&row);
            rows.push(row);
        }
        let wanted = NSSize::new(SIDE, 8.0 + (entries.len() as f64) * ROW_STEP);
        let now = self.list.frame().size;
        if now.width != wanted.width || now.height != wanted.height {
            self.list.setFrameSize(wanted);
        }
        self.list.select((!entries.is_empty()).then_some(selected));
        for (index, (row, entry)) in rows.iter().zip(entries).enumerate() {
            row.set_name(&entry.name);
            row.set_tint(entry.look.color);
            row.set_live(entry.running.is_some());
            row.set_on(index == selected);
            row.describe(&match entry.running {
                Some(_) => format!("{}, running", entry.name),
                None => entry.name.clone(),
            });
        }
        // 选中的换了人：把它滚到看得见的地方。
        let name = entries.get(selected).map(|entry| entry.name.clone());
        if *self.shown.borrow() != name {
            if name.is_some() {
                self.list
                    .scrollRectToVisible(theme::inset(row_rect(selected), -4.0));
            }
            *self.shown.borrow_mut() = name;
        }
        // 滚动条该不该出现，由内容的高度定。
        self.scroll
            .reflectScrolledClipView(&self.scroll.contentView());
    }

    /// 键盘焦点在列表的哪一行上（不在行上就是没有）。
    fn focused_row(&self) -> bool {
        self.rows.borrow().iter().any(|row| row.focused())
    }

    fn act(self: &Rc<Self>, act: Act) {
        match act {
            Act::Row(index) => {
                self.recording.set(false);
                let name = self.entries().get(index).map(|entry| entry.name.clone());
                if name.is_some() {
                    *self.selected.borrow_mut() = name;
                }
            }
            Act::Step(step) => {
                self.recording.set(false);
                let entries = self.entries();
                let current = self.selected.borrow().clone();
                let selected = current
                    .and_then(|name| entries.iter().position(|entry| entry.name == name))
                    .unwrap_or(0);
                let Some(next) = stepped(selected, step, entries.len()) else {
                    return;
                };
                *self.selected.borrow_mut() = entries.get(next).map(|entry| entry.name.clone());
                // 焦点本来在某一行上的话，跟着挪到新选中的那一行。
                let follow = self.focused_row();
                self.refresh();
                if follow && let Some(row) = self.rows.borrow().get(next) {
                    self.window.makeFirstResponder(Some(row));
                }
                return;
            }
            Act::Color(index) => {
                if let Some((_, color)) = PALETTE.get(index) {
                    self.restyle(|look| look.color = *color);
                }
            }
            Act::Border => self.restyle(|look| look.border = !look.border),
            Act::Label => self.restyle(|look| look.label = !look.label),
            Act::Menu => self.restyle(|look| look.menu = !look.menu),
            Act::Reveal => self.reveal(),
            Act::Primary => {
                if let Some(entry) = self.current() {
                    self.start(
                        &["launch", &entry.name],
                        format!("Opening {}…", entry.name),
                        None,
                    );
                }
            }
            Act::Delete => self.ask_delete(),
            Act::Quit => self.quit_profile(),
            Act::Create => self.ask_create(),
            Act::Record => {
                if self.recording.get() {
                    self.recording.set(false);
                } else if self
                    .current()
                    .is_some_and(|entry| entry.look.shortcut.is_some())
                {
                    self.restyle(|look| look.shortcut = None);
                } else {
                    // 键要送到画布上才录得到：把键盘焦点交给它。
                    self.recording.set(true);
                    self.window.makeFirstResponder(Some(&self.canvas));
                }
            }
            Act::Keys(keys) => {
                self.recording.set(false);
                if let Some(keys) = keys {
                    self.assign(keys);
                }
            }
            Act::Tune => {
                self.slider.setHidden(!self.slider.isHidden());
            }
            Act::Opacity => {
                let opacity = self
                    .slider
                    .doubleValue()
                    .clamp(theme::MIN_OPACITY, theme::MAX_OPACITY);
                self.opacity.set(opacity);
                // 存不上不碍事：这次照样生效，只是下次打开回到原来的。
                if self.sample.is_none() {
                    let _ = theme::save_opacity(&self.places.root, opacity);
                }
            }
        }
        self.refresh();
    }

    /// 选中的那个 profile “占了多少地方、哪天建的”。大小在别的线程上数（目录大的话要数一阵），
    /// 数完之前先写“Measuring…”，之后隔一阵重数一次。
    fn size_text(&self, entry: &Entry) -> String {
        if self.sample.is_some() {
            return "1.2 GB  ·  created Jun 30".to_owned();
        }
        let mut sizes = self.sizes.borrow_mut();
        while let Ok((name, bytes)) = self.counted.1.try_recv() {
            let known = sizes.entry(name).or_insert_with(Sized::new);
            known.bytes = Some(bytes);
            known.counting = false;
        }
        let known = sizes.entry(entry.name.clone()).or_insert_with(Sized::new);
        let due = known
            .asked
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(SIZE_SECS));
        if due && !known.counting {
            known.counting = true;
            known.asked = Some(Instant::now());
            let (name, folder, done) = (
                entry.name.clone(),
                entry.folder.clone(),
                self.counted.0.clone(),
            );
            std::thread::spawn(move || {
                let _ = done.send((name, crate::disk::folder_bytes(&folder)));
            });
        }
        let size = match known.bytes {
            Some(bytes) => crate::disk::human(bytes),
            None => "Measuring…".to_owned(),
        };
        match crate::disk::created(&entry.folder) {
            Some(day) => format!("{size}  ·  created {day}"),
            None if entry.folder.exists() => size,
            None => "Nothing yet — it is made when the profile opens".to_owned(),
        }
    }

    /// 改选中那个 profile 的外观设置。正在运行的话，它自己会发现文件变了。
    fn restyle(&self, change: impl FnOnce(&mut Look)) {
        let Some(entry) = self.current() else {
            return;
        };
        let Ok(profile) = Profile::new(&self.places.root, &entry.name) else {
            return;
        };
        let mut look = look::load(&profile);
        change(&mut look);
        if let Err(e) = look::save(&profile, &look) {
            self.tell("Couldn't save the setting", &e.to_string());
        }
    }

    /// 把这组键设成选中那个 profile 的快捷键。别的 profile 已经用着同一组就不设：
    /// 系统里同一组键只有一个登记得上，后来的那个会悄悄失灵。
    fn assign(&self, keys: Shortcut) {
        let Some(current) = self.current() else {
            return;
        };
        let taken = self
            .entries()
            .into_iter()
            .find(|entry| entry.name != current.name && entry.look.shortcut == Some(keys));
        if let Some(other) = taken {
            self.tell(
                "That shortcut is already in use",
                &format!(
                    "{} is the shortcut for {}. Pick another one, or clear it there first.",
                    keys.symbols(),
                    other.name
                ),
            );
            return;
        }
        self.restyle(|look| look.shortcut = Some(keys));
    }

    fn reveal(&self) {
        let Some(entry) = self.current() else {
            return;
        };
        // 还没启动过的话数据目录还不存在，那就打开它上面那一层。
        let folder = if tools::exists(&entry.folder) {
            Some(entry.folder.as_path())
        } else {
            entry.folder.parent()
        };
        if let Some(Err(e)) = folder.map(tools::open_file) {
            self.tell("Couldn't open the folder", &e);
        }
    }

    /// 请选中的那个 profile 的 Claude 退出（和在它里面按 ⌘Q 一样，它可以先收尾）。
    fn quit_profile(&self) {
        let Some(pid) = self.current().and_then(|entry| entry.running) else {
            return;
        };
        let asked = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .is_some_and(|app| app.terminate());
        if !asked {
            self.tell(
                "Couldn't ask it to quit",
                "Switch to that Claude and quit it there with ⌘Q.",
            );
        }
    }

    /// 菜单栏图标请我们到前台来并选中某个 profile：它把名字写在一个小文件里。读到了就照办，并把文件删掉。
    fn summoned(&self) {
        if self.sample.is_some() {
            return;
        }
        let path = crate::manager::select_path(&self.places);
        let Ok(name) = std::fs::read_to_string(&path) else {
            return;
        };
        let _ = std::fs::remove_file(&path);
        let name = name.trim();
        if self.entries().iter().any(|entry| entry.name == name) {
            *self.selected.borrow_mut() = Some(name.to_owned());
        }
        self.window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        self.app.activateIgnoringOtherApps(true);
    }

    fn ask_delete(self: &Rc<Self>) {
        let Some(entry) = self.current() else {
            return;
        };
        if entry.running.is_some() {
            self.tell(
                &format!("{} is running", entry.name),
                "Quit its Claude first, then delete the profile.",
            );
            return;
        }
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str(&format!("Delete “{}”?", entry.name)));
        alert.setInformativeText(&NSString::from_str(
            "This removes its Dock app and its copy of Claude. Its data stays on disk unless you tick the box below, so creating a profile with the same name later brings the sign-in back.",
        ));
        alert.setShowsSuppressionButton(true);
        if let Some(also) = alert.suppressionButton() {
            also.setTitle(&NSString::from_str(
                "Also delete its data (sign-in and local settings)",
            ));
        }
        alert.addButtonWithTitle(&NSString::from_str("Delete"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return;
        }
        let with_data = alert
            .suppressionButton()
            .is_some_and(|also| also.state() == NSControlStateValueOn);
        self.delete_named(&entry.name, with_data);
    }

    fn delete_named(&self, name: &str, with_data: bool) {
        let mut args = vec!["profile", "delete", name];
        if with_data {
            args.push("--with-data");
        }
        self.start(&args, format!("Deleting {name}…"), None);
    }

    fn ask_create(self: &Rc<Self>) {
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str("New Profile"));
        alert.setInformativeText(&NSString::from_str(
            "Name it after the account, for example work or personal. The name shows in the Dock and on the window label.",
        ));
        let field = NSTextField::textFieldWithString(&NSString::new(), self.mtm);
        field.setFrame(rect(0.0, 0.0, 260.0, 24.0));
        field.setPlaceholderString(Some(&NSString::from_str("Name")));
        alert.setAccessoryView(Some(&field));
        alert.addButtonWithTitle(&NSString::from_str("Create"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.window().setInitialFirstResponder(Some(&field));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return;
        }
        self.create_named(field.stringValue().to_string().trim());
    }

    fn create_named(&self, name: &str) {
        if let Err(e) = profile::validate_name(name) {
            self.tell("That name won't work", &name_problem(e));
            return;
        }
        if self.entries().iter().any(|entry| entry.name == name) {
            self.tell(
                "That name is taken",
                &format!("There is already a profile called “{name}”."),
            );
            return;
        }
        self.start(
            &["profile", "create", name],
            format!("Creating {name}… (cloning Claude takes a few seconds)"),
            Some(name.to_owned()),
        );
    }

    /// 叫旁边的命令行程序去做一件事。一次只做一件；做完没有由 `tick` 来看。
    fn start(&self, args: &[&str], what: String, select: Option<String>) {
        if self.job.borrow().is_some() {
            return;
        }
        let Some(cli) = &self.cli else {
            self.tell(
                "Part of the app is missing",
                "The claude-profiles command-line program should sit next to this one. Reinstall with: claude-profiles manager install",
            );
            return;
        };
        let output = std::env::temp_dir().join(format!(
            "claude-profiles-manager-{}.txt",
            std::process::id()
        ));
        let sinks = std::fs::File::create(&output).and_then(|file| Ok((file.try_clone()?, file)));
        let (out, err) = match sinks {
            Ok((out, err)) => (Stdio::from(out), Stdio::from(err)),
            Err(_) => (Stdio::null(), Stdio::null()),
        };
        let spawned = Command::new(cli)
            .args(args)
            .env(profile::ENV_ROOT, &self.places.root)
            .env(profile::ENV_ORIGINAL, &self.places.original)
            .env(profile::ENV_APPS, &self.places.apps)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn();
        match spawned {
            Ok(child) => {
                *self.job.borrow_mut() = Some(Job {
                    child,
                    what,
                    output,
                    select,
                });
            }
            Err(e) => self.tell("Couldn't run claude-profiles", &e.to_string()),
        }
    }

    /// 交出去的那件事做完了没有。做完了：成了就选中新建的那个，没成就把命令行说的话给人看。
    fn settle(&self) {
        let finished = match self.job.borrow_mut().as_mut() {
            Some(job) => match job.child.try_wait() {
                Ok(Some(status)) => Some(status.success()),
                Ok(None) => None,
                Err(_) => Some(false),
            },
            None => None,
        };
        let Some(succeeded) = finished else {
            return;
        };
        let Some(job) = self.job.borrow_mut().take() else {
            return;
        };
        let said = std::fs::read_to_string(&job.output).unwrap_or_default();
        let _ = std::fs::remove_file(&job.output);
        if succeeded {
            if job.select.is_some() {
                *self.selected.borrow_mut() = job.select;
            }
        } else {
            let said = said.trim();
            let tail: String = said
                .chars()
                .skip(said.chars().count().saturating_sub(600))
                .collect();
            self.refresh();
            self.tell(
                &format!("{} didn't work", job.what.trim_end_matches('…')),
                &tail,
            );
        }
    }

    fn tell(&self, title: &str, detail: &str) {
        // 测试的时候没有人来点“好”，就只记下来。
        if std::env::var_os(ENV_SECS).is_some() {
            eprintln!("{title}: {detail}");
            return;
        }
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(detail));
        alert.runModal();
    }

    /// 每半秒一次：看交出去的事、重读、窗口被关了就退出。
    fn tick(self: &Rc<Self>) {
        if !self.window.isVisible() {
            self.app.terminate(None);
            return;
        }
        self.settle();
        self.summoned();
        self.refresh();
        let me = self.clone();
        let _ = super::after(TICK_SECS, move || me.tick());
    }

    /// 测试用：照着步骤自己点。能点真按钮的就点真按钮。
    fn perform(self: &Rc<Self>, step: &str) {
        let click = |button: &NSButton| {
            // SAFETY: 在主线程上，发送者传空是允许的。
            unsafe { button.performClick(None) }
        };
        match step.split_once(':') {
            Some(("select", name)) => {
                *self.selected.borrow_mut() = Some(name.to_owned());
                self.refresh();
            }
            Some(("color", index)) => {
                if let Ok(index) = index.parse() {
                    self.act(Act::Color(index));
                }
            }
            Some(("create", name)) => {
                self.create_named(name);
                self.refresh();
            }
            _ => match step {
                "wait" => {}
                "primary" => click(&self.primary),
                "border" => click(&self.border),
                "label" => click(&self.label),
                "menu" => click(&self.menu),
                "delete" => {
                    if let Some(entry) = self.current() {
                        self.delete_named(&entry.name, true);
                        self.refresh();
                    }
                }
                _ => eprintln!("unknown step {step:?}"),
            },
        }
    }
}

/// 菜单栏：应用菜单（关于、隐藏、退出）、File（新建、关窗口）、Edit（剪贴：没有它们，输名字的框里按不了 ⌘V）、
/// Profile（对选中的那个：打开、在 Finder 里显示、删除）、Window。
/// 返回整条菜单栏、Window 菜单（交给系统去填窗口列表）、Profile 菜单里那三项（要跟着选中的情况变）。
fn main_menu(
    mtm: MainThreadMarker,
    target: &AnyObject,
) -> (
    Retained<NSMenu>,
    Retained<NSMenu>,
    Vec<Retained<NSMenuItem>>,
) {
    let item = |title: &str, action: Option<Sel>, key: &str| {
        // SAFETY: 标题和快捷键是有效的字符串；选择器由 AppKit 自己的类或者 `Handler` 实现。
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                action,
                &NSString::from_str(key),
            )
        }
    };
    // 发给我们自己的那几项：目标对象由管理窗口留着，活到进程结束。
    let ours = |title: &str, action: Sel, key: &str| {
        let entry = item(title, Some(action), key);
        // SAFETY: 目标对象实现了这个选择器，活得比菜单久。
        unsafe { entry.setTarget(Some(target)) };
        entry
    };
    let bar = NSMenu::new(mtm);
    let add = |title: &str, entries: &[Retained<NSMenuItem>]| {
        let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title));
        for entry in entries {
            menu.addItem(entry);
        }
        let holder = item(title, None, "");
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
        menu
    };
    let others = item("Hide Others", Some(sel!(hideOtherApplications:)), "h");
    others
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    add(
        "Claude Profiles",
        &[
            item(
                "About Claude Profiles",
                Some(sel!(orderFrontStandardAboutPanel:)),
                "",
            ),
            NSMenuItem::separatorItem(mtm),
            item("Hide Claude Profiles", Some(sel!(hide:)), "h"),
            others,
            item("Show All", Some(sel!(unhideAllApplications:)), ""),
            NSMenuItem::separatorItem(mtm),
            item("Quit Claude Profiles", Some(sel!(terminate:)), "q"),
        ],
    );
    add(
        "File",
        &[
            ours("New Profile…", sel!(create:), "n"),
            NSMenuItem::separatorItem(mtm),
            item("Close Window", Some(sel!(performClose:)), "w"),
        ],
    );
    add(
        "Edit",
        &[
            item("Undo", Some(sel!(undo:)), "z"),
            item("Redo", Some(sel!(redo:)), "Z"),
            NSMenuItem::separatorItem(mtm),
            item("Cut", Some(sel!(cut:)), "x"),
            item("Copy", Some(sel!(copy:)), "c"),
            item("Paste", Some(sel!(paste:)), "v"),
            item("Select All", Some(sel!(selectAll:)), "a"),
        ],
    );
    let items = vec![
        ours("Open", sel!(primary:), "o"),
        ours("Show in Finder", sel!(reveal:), "R"),
        // ⌘⌫，和 Finder 里“移到废纸篓”一样。
        ours("Delete…", sel!(remove:), "\u{8}"),
    ];
    let profile = add(
        "Profile",
        &[
            items[0].clone(),
            items[1].clone(),
            NSMenuItem::separatorItem(mtm),
            items[2].clone(),
        ],
    );
    // 这三项能不能用由我们说了算（看有没有选中的 profile、是不是正忙着），不让系统自己猜。
    profile.setAutoenablesItems(false);
    let windows = add(
        "Window",
        &[
            item("Minimize", Some(sel!(performMiniaturize:)), "m"),
            NSMenuItem::separatorItem(mtm),
            item("Bring All to Front", Some(sel!(arrangeInFront:)), ""),
        ],
    );
    (bar, windows, items)
}

/// 打开管理窗口，一直到它被关掉。
pub fn run(places: Places) -> ExitCode {
    let Some((mtm, app)) = super::start(NSApplicationActivationPolicy::Regular) else {
        return ExitCode::FAILURE;
    };
    let manager = Manager::build(mtm, app.clone(), places, None);
    manager.window.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    manager.tick();

    if let Ok(script) = std::env::var(ENV_SCRIPT) {
        for (index, step) in script.split(',').enumerate() {
            let (me, step) = (manager.clone(), step.trim().to_owned());
            let _ = super::after(1.0 + index as f64, move || me.perform(&step));
        }
    }
    if let Some(secs) = std::env::var(ENV_SECS)
        .ok()
        .and_then(|secs| secs.parse::<u64>().ok())
    {
        let quit = app.clone();
        let _ = super::after(secs as f64, move || quit.terminate(None));
        // 主线程万一卡住，还有另一个线程兜底。
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs + 3));
            std::process::exit(1);
        });
    }
    app.run();
    ExitCode::SUCCESS
}

/// 探测用的几个做样子的 profile：`count` 是要几个（0 就是空的；多了能看列表滚起来什么样）。
fn samples(count: usize) -> Vec<Entry> {
    let sample = |name: &str, color: usize, running: Option<i32>| Entry {
        name: name.to_owned(),
        look: Look {
            // 在运行的那个设了快捷键，别的没有：两种样子都看得到。
            shortcut: running.and_then(|_| Shortcut::parse("ctrl+opt+1")),
            ..Look::with_color(PALETTE[color % PALETTE.len()].1)
        },
        running,
        version: "18.19841.1".to_owned(),
        folder: PathBuf::from(format!(
            "/Users/me/Library/Application Support/claude-profiles/profiles/{name}/Claude-{name}"
        )),
        // 在运行的那个有用量，别的没有：两种样子都看得到。
        usage: running.map(|_| Usage {
            five_hour: Some(39),
            weekly: Some(92),
            at_ms: now_ms().saturating_sub(3 * 3_600_000),
        }),
        size: String::new(),
    };
    let named = [
        sample("work", 1, Some(4242)),
        sample("personal", 0, None),
        sample("side project", 2, None),
        sample("客户", 4, None),
    ];
    let extra = (named.len()..count).map(|index| sample(&format!("client {index}"), index, None));
    named.into_iter().chain(extra).take(count).collect()
}

/// 不弹出来，列出管理窗口交给辅助功能的东西（读屏的人听得到什么、各在哪）。探测用。
pub fn spoken_tree(mtm: MainThreadMarker, count: usize) -> Vec<String> {
    let app = NSApplication::sharedApplication(mtm);
    let places = Places::new(PathBuf::new(), PathBuf::new(), PathBuf::new());
    let manager = Manager::build(mtm, app, places, Some(samples(count)));
    super::ax::tree(&manager.window)
}

/// 不弹出来，把管理窗口画成一张 PNG，里面是几个做样子的 profile。探测用。
pub fn render(mtm: MainThreadMarker, dark: bool, count: usize, out: &Path) -> Result<(), String> {
    let app = NSApplication::sharedApplication(mtm);
    let entries = samples(count);
    let places = Places::new(PathBuf::new(), PathBuf::new(), PathBuf::new());
    let manager = Manager::build(mtm, app, places, Some(entries));
    // SAFETY: AppKit 导出的两个常量，进程存续期间一直有效。
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name).ok_or("no such appearance")?;
    manager.window.setAppearance(Some(&appearance));
    super::write_png(&manager.canvas, if dark { 0.17 } else { 0.93 }, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::Version;

    fn entry(name: &str, running: Option<i32>) -> Entry {
        Entry {
            name: name.to_owned(),
            look: Look::with_color(PALETTE[0].1),
            running,
            version: "1.2".to_owned(),
            folder: PathBuf::from(format!("/data/{name}")),
            usage: None,
            size: "1.2 GB".to_owned(),
        }
    }

    #[test]
    fn the_arrow_keys_stop_at_both_ends() {
        assert_eq!(stepped(0, 1, 3), Some(1));
        assert_eq!(stepped(2, 1, 3), Some(2));
        assert_eq!(stepped(0, -1, 3), Some(0));
        assert_eq!(stepped(2, -1, 3), Some(1));
        // 列表变短了，原来选中的位置已经不存在：落到最后一个。
        assert_eq!(stepped(9, 1, 3), Some(2));
        assert_eq!(stepped(0, 1, 0), None);
    }

    #[test]
    fn the_swatches_fit_in_the_detail_pane() {
        let last = swatch_rect(PALETTE.len() - 1);
        assert!(last.origin.x + last.size.width < RIGHT);
    }

    #[test]
    fn everything_drawn_is_also_spoken() {
        let model = Model {
            entries: vec![entry("work", Some(42)), entry("home", None)],
            selected: 0,
            note: "Opening work…".to_owned(),
            opacity: 1.0,
            recording: false,
        };
        let said: Vec<String> = spoken(&model).into_iter().map(|(text, _)| text).collect();
        for wanted in [
            "Profiles",
            "work",
            "Running, pid 42",
            "Claude: 1.2",
            "Data folder: /data/work",
            "Color",
            "Show",
            "Claude Code: Shared with your regular Claude Code",
            "5-hour limit: No data yet",
            "Size: 1.2 GB",
            "Version 0.1.0",
            "Opening work…",
        ] {
            assert!(
                said.iter().any(|text| text == wanted),
                "缺 {wanted:?}：{said:?}"
            );
        }
        // 每一段都有地方：读屏的光标要框得住它。
        for (_, frame) in spoken(&model) {
            assert!(frame.size.width > 0.0 && frame.size.height > 0.0);
            assert!(frame.origin.x + frame.size.width <= WIDTH);
        }
        let empty: Vec<String> = spoken(&Model::default())
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert!(empty.iter().any(|text| text == EMPTY_TITLE));
        assert!(!empty.iter().any(|text| text.is_empty()));
    }

    #[test]
    fn the_home_folder_is_written_as_a_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(homely(Path::new("/Users/me/a/b"), Some(home)), "~/a/b");
        assert_eq!(homely(Path::new("/tmp/a"), Some(home)), "/tmp/a");
        assert_eq!(homely(Path::new("/tmp/a"), None), "/tmp/a");
    }

    #[test]
    fn the_version_line_says_when_a_newer_claude_is_waiting() {
        let v = |text: &str| Bundle::Present(Version::parse(text).expect("是版本号"));
        assert_eq!(version_text(&v("1.2"), &v("1.2")), "1.2");
        assert_eq!(
            version_text(&v("1.2"), &v("1.3")),
            "1.2  →  1.3 the next time it opens"
        );
        assert_eq!(version_text(&v("1.2"), &Bundle::Missing), "1.2");
        assert!(version_text(&Bundle::Missing, &v("1.3")).starts_with("No copy yet"));
    }

    #[test]
    fn every_name_problem_has_words() {
        for error in [
            NameError::Empty,
            NameError::TooLong,
            NameError::BadChar('/'),
            NameError::BadEdge,
            NameError::Reserved,
        ] {
            assert!(!name_problem(error).is_empty());
        }
    }

    #[test]
    fn the_shortcut_row_says_what_is_going_on() {
        let keys = Shortcut::parse("ctrl+opt+1");
        assert_eq!(shortcut_text(None, false), "None");
        assert!(shortcut_text(keys, false).starts_with("⌃⌥1"));
        assert!(shortcut_text(keys, true).starts_with("Press the keys"));
        assert_eq!(record_title(None, false), "Record…");
        assert_eq!(record_title(keys, false), "Clear");
        assert_eq!(record_title(keys, true), "Cancel");
        assert_eq!(record_title(None, true), "Cancel");
    }

    #[test]
    fn a_key_press_becomes_a_shortcut_only_with_a_real_modifier() {
        let flags = NSEventModifierFlags::Control | NSEventModifierFlags::Option;
        let keys = keys_of(18, flags);
        assert_eq!(Some(keys), Shortcut::parse("ctrl+opt+1"));
        assert!(keys.usable());
        // 光一个字母、只带 shift、不认识的键（53 是 Esc）：都不算。
        assert!(!keys_of(40, NSEventModifierFlags::empty()).usable());
        assert!(!keys_of(40, NSEventModifierFlags::Shift).usable());
        assert!(!keys_of(KEY_ESCAPE, NSEventModifierFlags::Command).usable());
        // 大写锁定之类别的标志位不碍事。
        assert_eq!(keys_of(18, flags | NSEventModifierFlags::CapsLock), keys);
    }
}
