//! 管理界面：一个窗口，左边是 profile 列表，右边是选中那个的详情和操作。界面上的字都是英文。
//!
//! 这里只管“画成什么样、点了什么”。列表里的东西每半秒从磁盘和进程表现读一次；
//! 改外观设置是直接写那个小文件（正在运行的 profile 自己会发现）；
//! 建、删、启动这三件要动副本和进程的事，交给旁边的命令行程序去做，逻辑只有那一份。
//!
//! 列表和详情是自己画的（一个视图），按钮和勾选框是真的控件。窗口大小固定，所以位置都是写死的数。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezierPath, NSButton, NSColor,
    NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSMenu, NSMenuItem, NSResponder,
    NSSlider, NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{NSPoint, NSRect, NSString};

use super::glow::{GlowButton, Kind};
use super::theme::{self, Theme, Weight, rect};
use crate::bundle::Bundle;
use crate::look::{self, Look, PALETTE};
use crate::manager::CLI;
use crate::procs;
use crate::profile::{self, NameError, Places, Profile};
use crate::tools;
use crate::wrapper;

const WIDTH: f64 = 860.0;
const HEIGHT: f64 = 560.0;
/// 左边列表那一栏的宽度。
const SIDE: f64 = 232.0;
/// 右边详情的左右边界。
const LEFT: f64 = SIDE + 36.0;
const RIGHT: f64 = WIDTH - 36.0;
/// 列表的第一行从哪开始。上面留给标题栏（标题栏是透明的，窗口内容一直铺到顶）和“Profiles”这个小标题。
const ROW_TOP: f64 = 84.0;
const ROW_STEP: f64 = 40.0;
/// 详情里那张卡片从哪开始、里面每行多高、行里的标签和值从哪开始写。
const INFO_TOP: f64 = 150.0;
const INFO_STEP: f64 = 48.0;
const INFO_LINES: usize = 5;
const LABEL: f64 = LEFT + 18.0;
const VALUE: f64 = LEFT + 150.0;
const SWATCH: f64 = 22.0;
const SWATCH_STEP: f64 = 33.0;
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
}

/// 人做了什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    /// 点了列表里的第几行。
    Row(usize),
    /// 点了第几个颜色。
    Color(usize),
    /// 大按钮：启动，或者切到前台。
    Primary,
    Reveal,
    Border,
    Label,
    Menu,
    Delete,
    Create,
    /// 拖了半透明程度的滑块。
    Opacity,
}

fn inside(area: NSRect, at: NSPoint) -> bool {
    at.x >= area.origin.x
        && at.x < area.origin.x + area.size.width
        && at.y >= area.origin.y
        && at.y < area.origin.y + area.size.height
}

fn row_rect(index: usize) -> NSRect {
    rect(
        12.0,
        ROW_TOP + (index as f64) * ROW_STEP,
        SIDE - 24.0,
        ROW_STEP - 4.0,
    )
}

fn info_y(line: usize) -> f64 {
    INFO_TOP + (line as f64) * INFO_STEP
}

fn swatch_rect(index: usize) -> NSRect {
    rect(
        VALUE + (index as f64) * SWATCH_STEP,
        info_y(2) + (INFO_STEP - SWATCH) / 2.0,
        SWATCH,
        SWATCH,
    )
}

/// 点在这个位置算点了什么。只管自己画的那两样（列表行、颜色）；控件自己会收点击。
fn hit(entries: usize, at: NSPoint) -> Option<Act> {
    if let Some(row) = (0..entries).find(|row| inside(row_rect(*row), at)) {
        return Some(Act::Row(row));
    }
    if entries == 0 {
        return None;
    }
    // 颜色点得着的范围比画出来的大一圈，好点。
    (0..PALETTE.len())
        .find(|index| {
            let spot = swatch_rect(*index);
            inside(
                rect(
                    spot.origin.x - 4.0,
                    spot.origin.y - 4.0,
                    SWATCH + 8.0,
                    SWATCH + 8.0,
                ),
                at,
            )
        })
        .map(Act::Color)
}

/// 太长的字中间用省略号代替。
fn middle(text: &str, limit: usize) -> String {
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
                folder,
                name,
            })
        })
        .collect()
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

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let entries = self.ivars().model.borrow().entries.len();
            if let Some(act) = hit(entries, at) {
                send(&self.ivars().slot, act);
            }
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

    /// 换成新的内容。没变就不重画。
    fn show(&self, model: Model) {
        if *self.ivars().model.borrow() == model {
            return;
        }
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
            "PROFILES",
            24.0,
            ROW_TOP - 26.0,
            &body(10.5, Weight::Semibold),
            &theme.tertiary(),
        );
        for (index, entry) in model.entries.iter().enumerate() {
            let row = row_rect(index);
            let chosen = index == model.selected;
            if chosen {
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(row, 9.0, 9.0);
                theme.selected().setFill();
                path.fill();
            }
            theme::orb(
                rect(row.origin.x + 10.0, row.origin.y + 7.0, 22.0, 22.0),
                entry.look.color,
                &entry.name,
                if chosen { 0.55 } else { 0.0 },
                true,
            );
            let ink = if chosen {
                theme.text()
            } else {
                theme.secondary()
            };
            theme::write(
                &middle(&entry.name, 18),
                row.origin.x + 42.0,
                row.origin.y + 9.0,
                &body(
                    13.0,
                    if chosen {
                        Weight::Semibold
                    } else {
                        Weight::Medium
                    },
                ),
                &ink,
            );
            if entry.running.is_some() {
                let dot = NSBezierPath::bezierPathWithOvalInRect(rect(
                    row.origin.x + row.size.width - 19.0,
                    row.origin.y + 14.5,
                    7.0,
                    7.0,
                ));
                theme::with_glow(theme::LIVE, 0.9, 5.0, || {
                    theme::solid(theme::LIVE, 1.0).setFill();
                    dot.fill();
                });
            }
        }
        theme::write(
            "TRANSLUCENCY",
            24.0,
            HEIGHT - 58.0,
            &body(9.5, Weight::Semibold),
            &theme.tertiary(),
        );

        let Some(entry) = model.entries.get(model.selected) else {
            theme::orb(rect(LEFT, 150.0, 56.0, 56.0), theme::ACCENT, "", 0.6, true);
            theme::write(
                "No profiles yet",
                LEFT,
                226.0,
                &theme::font(30.0, Weight::Semibold, true),
                &theme.text(),
            );
            for (index, text) in [
                "Make one for each Claude account you use.",
                "Each gets its own sign-in, its own Dock icon and its own window color.",
            ]
            .iter()
            .enumerate()
            {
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
                HEIGHT - 64.0,
                &body(12.0, Weight::Regular),
                &theme.secondary(),
            );
            return;
        };

        // 头：大圆点、衬线体的名字、状态。
        theme::orb(
            rect(LEFT, 54.0, 64.0, 64.0),
            entry.look.color,
            &entry.name,
            0.6,
            true,
        );
        theme::write(
            &middle(&entry.name, 24),
            LEFT + 84.0,
            54.0,
            &theme::font(32.0, Weight::Semibold, true),
            &theme.text(),
        );
        let (dot, status) = match entry.running {
            Some(pid) => (Some(theme::LIVE), format!("Running  ·  pid {pid}")),
            None => (None, "Not running".to_owned()),
        };
        let spot = NSBezierPath::bezierPathWithOvalInRect(rect(LEFT + 86.0, 103.0, 8.0, 8.0));
        match dot {
            Some(color) => theme::with_glow(color, 0.9, 6.0, || {
                theme::solid(color, 1.0).setFill();
                spot.fill();
            }),
            None => {
                theme.tertiary().setFill();
                spot.fill();
            }
        }
        theme::write(
            &status,
            LEFT + 102.0,
            98.0,
            &body(13.0, Weight::Regular),
            &theme.secondary(),
        );

        // 卡片：几行设置垫在一块圆角的底上，行与行之间一道细线。
        let card = rect(
            LEFT,
            INFO_TOP,
            RIGHT - LEFT,
            (INFO_LINES as f64) * INFO_STEP,
        );
        let plate = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(card, 14.0, 14.0);
        theme.card().setFill();
        plate.fill();
        let edge = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            theme::inset(card, 0.5),
            14.0,
            14.0,
        );
        edge.setLineWidth(1.0);
        theme.hairline().setStroke();
        edge.stroke();

        let home = std::env::var_os("HOME").map(PathBuf::from);
        let folder = middle(&homely(&entry.folder, home.as_deref()), 36);
        let lines: [(&str, &str); INFO_LINES] = [
            ("Claude", entry.version.as_str()),
            ("Data folder", folder.as_str()),
            ("Color", ""),
            ("Show", ""),
            ("Claude Code", "Shared with your regular Claude Code"),
        ];
        for (index, (label, value)) in lines.iter().enumerate() {
            let y = info_y(index);
            if index > 0 {
                theme.hairline().setFill();
                NSBezierPath::fillRect(rect(LABEL, y, RIGHT - 18.0 - LABEL, 1.0));
            }
            theme::write(
                label,
                LABEL,
                y + 15.5,
                &body(13.0, Weight::Regular),
                &theme.secondary(),
            );
            theme::write(
                value,
                VALUE,
                y + 15.5,
                &body(13.0, Weight::Medium),
                &theme.text(),
            );
        }
        for (index, (_, color)) in PALETTE.iter().enumerate() {
            let spot = swatch_rect(index);
            let current = *color == entry.look.color;
            theme::orb(spot, *color, "", if current { 0.75 } else { 0.0 }, true);
            if current {
                // 现在用的那个外面套一个圈。
                let ring = NSBezierPath::bezierPathWithOvalInRect(theme::inset(spot, -3.5));
                ring.setLineWidth(1.5);
                theme::solid(*color, 0.95).setStroke();
                ring.stroke();
            }
        }
        theme::write(
            &model.note,
            LEFT + 196.0,
            HEIGHT - 64.0,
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
    }
);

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
    _handler: Retained<Handler>,
    primary: Retained<GlowButton>,
    reveal: Retained<GlowButton>,
    border: Retained<GlowButton>,
    label: Retained<GlowButton>,
    menu: Retained<GlowButton>,
    delete: Retained<GlowButton>,
    create: Retained<GlowButton>,
    slider: Retained<NSSlider>,
    /// 表面那层颜色有多不透明。
    opacity: std::cell::Cell<f64>,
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
        window.center();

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
                rect(x, info_y(3) + 9.0, width, 30.0),
            )
        };
        let primary = button(
            "Open",
            Kind::Primary,
            sel!(primary:),
            rect(LEFT, HEIGHT - 76.0, 176.0, 38.0),
        );
        // 回车键对应它。
        primary.setKeyEquivalent(&NSString::from_str("\r"));
        let reveal = button(
            "Show in Finder",
            Kind::Quiet,
            sel!(reveal:),
            rect(RIGHT - 18.0 - 128.0, info_y(1) + 9.0, 128.0, 30.0),
        );
        let border = switch("Border", sel!(border:), VALUE, 100.0);
        let label = switch("Label", sel!(label:), VALUE + 112.0, 96.0);
        let menu = switch("Menu bar", sel!(menu:), VALUE + 216.0, 120.0);
        let delete = button(
            "Delete…",
            Kind::Danger,
            sel!(remove:),
            rect(RIGHT - 108.0, HEIGHT - 76.0, 108.0, 38.0),
        );
        let create = button(
            "New Profile",
            Kind::Quiet,
            sel!(create:),
            rect(16.0, HEIGHT - 110.0, SIDE - 32.0, 34.0),
        );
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
        slider.setFrame(rect(20.0, HEIGHT - 40.0, SIDE - 40.0, 20.0));
        canvas.addSubview(&slider);

        app.setMainMenu(Some(&main_menu(mtm, target)));

        let cli = std::env::current_exe()
            .ok()
            .map(|me| me.with_file_name(CLI))
            .filter(|cli| cli.is_file());
        let manager = Rc::new(Self {
            mtm,
            app,
            window,
            canvas,
            _handler: handler,
            primary,
            reveal,
            border,
            label,
            menu,
            delete,
            create,
            slider,
            opacity: std::cell::Cell::new(opacity),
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
        let entry = entries.get(selected).cloned();
        self.canvas.show(Model {
            entries,
            selected,
            note,
            opacity: self.opacity.get(),
        });

        let on = |yes: bool| {
            if yes {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            }
        };
        for button in [
            &self.primary,
            &self.reveal,
            &self.border,
            &self.label,
            &self.menu,
            &self.delete,
        ] {
            button.setHidden(entry.is_none());
        }
        self.create.setEnabled(!busy);
        if let Some(entry) = entry {
            let title = if entry.running.is_some() {
                "Bring to Front"
            } else {
                "Open"
            };
            self.primary.setTitle(&NSString::from_str(title));
            for button in [&self.primary, &self.border, &self.label, &self.menu] {
                button.set_tint(entry.look.color);
                NSView::setNeedsDisplay(button, true);
            }
            self.primary.setEnabled(!busy);
            self.delete.setEnabled(!busy);
            self.border.setState(on(entry.look.border));
            self.label.setState(on(entry.look.label));
            self.menu.setState(on(entry.look.menu));
        }
    }

    fn act(self: &Rc<Self>, act: Act) {
        match act {
            Act::Row(index) => {
                let name = self.entries().get(index).map(|entry| entry.name.clone());
                if name.is_some() {
                    *self.selected.borrow_mut() = name;
                }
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
            Act::Create => self.ask_create(),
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
                _ => eprintln!("不认识的步骤 {step:?}"),
            },
        }
    }
}

/// 菜单栏：应用菜单里的退出、File 里的新建、Edit 里的剪贴（没有它们，输名字的框里按不了 ⌘V）。
fn main_menu(mtm: MainThreadMarker, target: &AnyObject) -> Retained<NSMenu> {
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
    let bar = NSMenu::new(mtm);
    let add = |title: &str, entries: Vec<Retained<NSMenuItem>>| {
        let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title));
        for entry in entries {
            menu.addItem(&entry);
        }
        let holder = item(title, None, "");
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
    };
    add(
        "Claude Profiles",
        vec![item("Quit Claude Profiles", Some(sel!(terminate:)), "q")],
    );
    let new = item("New Profile…", Some(sel!(create:)), "n");
    // SAFETY: 目标对象由管理窗口留着，活到进程结束；它实现了这个选择器。
    unsafe { new.setTarget(Some(target)) };
    add(
        "File",
        vec![new, item("Close Window", Some(sel!(performClose:)), "w")],
    );
    add(
        "Edit",
        vec![
            item("Cut", Some(sel!(cut:)), "x"),
            item("Copy", Some(sel!(copy:)), "c"),
            item("Paste", Some(sel!(paste:)), "v"),
            item("Select All", Some(sel!(selectAll:)), "a"),
        ],
    );
    bar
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

/// 不弹出来，把管理窗口画成一张 PNG，里面是几个做样子的 profile。探测用。
pub fn render(mtm: MainThreadMarker, dark: bool, empty: bool, out: &Path) -> Result<(), String> {
    let app = NSApplication::sharedApplication(mtm);
    let sample = |name: &str, color: usize, running: Option<i32>| Entry {
        name: name.to_owned(),
        look: Look::with_color(PALETTE[color % PALETTE.len()].1),
        running,
        version: "18.19841.1".to_owned(),
        folder: PathBuf::from(format!(
            "/Users/me/Library/Application Support/claude-profiles/profiles/{name}/Claude-{name}"
        )),
    };
    let entries = if empty {
        Vec::new()
    } else {
        vec![
            sample("work", 1, Some(4242)),
            sample("personal", 0, None),
            sample("side project", 2, None),
            sample("客户", 4, None),
        ]
    };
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
    let appearance = NSAppearance::appearanceNamed(name).ok_or("没有这个外观")?;
    manager.window.setAppearance(Some(&appearance));
    super::write_png(&manager.canvas, if dark { 0.17 } else { 0.93 }, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::Version;

    #[test]
    fn a_click_lands_on_the_row_or_color_under_it() {
        let at = |x, y| NSPoint::new(x, y);
        assert_eq!(hit(3, at(60.0, ROW_TOP + 5.0)), Some(Act::Row(0)));
        assert_eq!(
            hit(3, at(60.0, ROW_TOP + 2.0 * ROW_STEP + 5.0)),
            Some(Act::Row(2))
        );
        // 第四行没有东西。
        assert_eq!(hit(3, at(60.0, ROW_TOP + 3.0 * ROW_STEP + 5.0)), None);
        let third = swatch_rect(2);
        assert_eq!(
            hit(3, at(third.origin.x + 10.0, third.origin.y + 10.0)),
            Some(Act::Color(2))
        );
        // 一个 profile 都没有的时候，颜色那一行不存在。
        assert_eq!(
            hit(0, at(third.origin.x + 10.0, third.origin.y + 10.0)),
            None
        );
        assert_eq!(hit(3, at(LEFT + 5.0, 300.0)), None);
    }

    #[test]
    fn the_swatches_fit_in_the_detail_pane() {
        let last = swatch_rect(PALETTE.len() - 1);
        assert!(last.origin.x + last.size.width < RIGHT);
    }

    #[test]
    fn long_text_loses_its_middle() {
        assert_eq!(middle("short", 10), "short");
        assert_eq!(middle("abcdefghijkl", 7), "abc…jkl");
        assert_eq!(middle("一二三四五六七八九十", 6).chars().count(), 6);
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
}
