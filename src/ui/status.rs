//! 菜单栏项：一个带颜色的小圆点，上面是 profile 名字里的第一个英文字母或数字（没有就空着）；
//! 点一下，下面弹出一块自己画的半透明面板（不是系统菜单：系统菜单的长相和透明度都改不了）。
//!
//! 面板里有：这是哪个 profile、它的 Claude 是哪个版本；需要人知道的事（关闭自更新失效的告警、
//! 原版已经是新版本、边框因为窗口太多被停用）；把它的 Claude 切到前台；边框和名字标签的开关。
//! 面板里的字都是英文；它有多透明跟着管理窗口里调的那个设置走。
//!
//! 这里只管“画成什么样、点了什么”。面板里该写什么由叠加层现算了交过来（[`Content`]），
//! 点了哪一项也只是告诉它（[`Choice`]）。面板窗口只建一个，之后只是摆出来和收起来。

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSBackingStoreType, NSBezierPath, NSColor, NSEvent, NSEventMask, NSImage, NSPanel,
    NSPopUpMenuWindowLevel, NSResponder, NSStatusBar, NSStatusItem, NSTrackingArea,
    NSTrackingAreaOptions, NSVariableStatusItemLength, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use super::theme::{self, Theme, Weight, rect};
use crate::look::Color;

/// 徽标那张图的边长。
const BADGE: f64 = 18.0;
/// 圆点的直径。比图小一圈，和系统自己的菜单栏图标差不多大。
const DISC: f64 = 15.0;
/// 右上角“有事要看”的小圆点的直径。
const DOT: f64 = 6.0;

/// 面板的宽度、圆角，和里面各段的高度。
const PANEL_WIDTH: f64 = 272.0;
const PANEL_RADIUS: f64 = 13.0;
const HEADER: f64 = 60.0;
const NOTICE: f64 = 22.0;
const ROW: f64 = 34.0;
const GAP: f64 = 9.0;
/// 面板离菜单栏多远。
const DROP: f64 = 6.0;

/// 菜单里点了哪一项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// 把这个 profile 的 Claude 切到前台。
    Front,
    /// 开关边框。
    Border,
    /// 开关名字标签。
    Label,
}

/// 菜单里该写的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    /// 第一行：哪个 profile、哪个版本。
    pub title: String,
    /// 需要人知道的事，一条一行。
    pub notices: Vec<Notice>,
    pub border: bool,
    pub label: bool,
    /// 这次运行里边框许不许画。不许的话，那两个开关是灰的。
    pub borders_allowed: bool,
}

/// 菜单里的一条提示：行里写短的，鼠标停上去看全的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub short: String,
    pub full: String,
}

impl Notice {
    /// 行里只写到第一个括号为止：括号里的细节留给鼠标停上去的时候看。中英文括号都认。
    pub fn new(full: impl Into<String>) -> Self {
        let full = full.into();
        let short = full
            .split_once(['（', '('])
            .map_or(full.as_str(), |(head, _)| head)
            .trim_end()
            .to_owned();
        Self { short, full }
    }
}

/// 面板里能点的三行，从上到下。
const ROWS: [(Choice, &str); 3] = [
    (Choice::Front, "Bring to Front"),
    (Choice::Border, "Window Border"),
    (Choice::Label, "Name Label"),
];

/// 第几行（能点的那三行）在面板里的位置。`notices` 是上面有几条提示。
fn row_rect(notices: usize, row: usize) -> NSRect {
    rect(
        6.0,
        rows_top(notices) + (row as f64) * ROW,
        PANEL_WIDTH - 12.0,
        ROW - 2.0,
    )
}

fn rows_top(notices: usize) -> f64 {
    let notes = if notices > 0 {
        (notices as f64) * NOTICE + 6.0
    } else {
        0.0
    };
    HEADER + notes + GAP
}

fn panel_height(notices: usize) -> f64 {
    rows_top(notices) + (ROWS.len() as f64) * ROW + 6.0
}

/// 点在面板的这个位置算点了第几行。
fn row_at(notices: usize, at: NSPoint) -> Option<usize> {
    (0..ROWS.len()).find(|row| {
        let area = row_rect(notices, *row);
        at.x >= area.origin.x
            && at.x < area.origin.x + area.size.width
            && at.y >= area.origin.y
            && at.y < area.origin.y + area.size.height
    })
}

/// 第一行拆成名字和版本两段：交过来的是“名字 · Claude 版本”。
fn split_title(title: &str) -> (&str, &str) {
    title.rsplit_once(" · ").unwrap_or((title, ""))
}

/// 太长的字后面用省略号代替。
fn clipped(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head: String = text.chars().take(limit.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

/// 点了哪一项告诉谁。
type Picked = Box<dyn Fn(Choice)>;

struct FaceIvars {
    content: RefCell<Option<Content>>,
    hover: Cell<Option<usize>>,
    color: Cell<Color>,
    opacity: Cell<f64>,
    /// 点了哪一项告诉谁。面板先建，知道该告诉谁在后，所以先空着。
    picked: RefCell<Option<Picked>>,
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只多了画图和收鼠标的方法，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FaceIvars]
    struct Face;

    impl Face {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        // 原点在左上角、y 往下长：从上往下排东西好算。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // 面板不是当前窗口的时候，第一下点击也要算数。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.point_at(Some(event));
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            self.point_at(Some(event));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.point_at(None);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            let Some(row) = self.row_under(event) else {
                return;
            };
            let choice = ROWS[row].0;
            // 先把回调拿出来再调：它会回头来收面板、改内容。
            let picked = self.ivars().picked.borrow_mut().take();
            if let Some(picked) = picked {
                picked(choice);
                let mut slot = self.ivars().picked.borrow_mut();
                if slot.is_none() {
                    *slot = Some(picked);
                }
            }
        }
    }
);

impl Face {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FaceIvars {
            content: RefCell::new(None),
            hover: Cell::new(None),
            color: Cell::new(theme::ACCENT),
            opacity: Cell::new(theme::DEFAULT_OPACITY),
            picked: RefCell::new(None),
        });
        let frame = rect(0.0, 0.0, PANEL_WIDTH, panel_height(0));
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        let owner: &AnyObject = &this;
        // SAFETY: 所有者是这个视图自己，它实现了鼠标进出和移动的方法；跟踪区域由视图留着。
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                options,
                Some(owner),
                None,
            )
        };
        this.addTrackingArea(&area);
        this
    }

    fn notices(&self) -> usize {
        self.ivars()
            .content
            .borrow()
            .as_ref()
            .map_or(0, |content| content.notices.len())
    }

    /// 这一行现在能不能点。
    fn usable(&self, row: usize) -> bool {
        row == 0
            || self
                .ivars()
                .content
                .borrow()
                .as_ref()
                .is_some_and(|content| content.borders_allowed)
    }

    fn row_under(&self, event: &NSEvent) -> Option<usize> {
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        row_at(self.notices(), at).filter(|row| self.usable(*row))
    }

    fn point_at(&self, event: Option<&NSEvent>) {
        let row = event.and_then(|event| self.row_under(event));
        if self.ivars().hover.replace(row) != row {
            self.setNeedsDisplay(true);
        }
    }

    fn draw(&self) {
        let ivars = self.ivars();
        let content = ivars.content.borrow();
        let Some(content) = content.as_ref() else {
            return;
        };
        let theme = Theme::of(self, ivars.opacity.get());
        let color = ivars.color.get();
        let bounds = self.bounds();
        let plate = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            bounds,
            PANEL_RADIUS,
            PANEL_RADIUS,
        );
        theme.surface().setFill();
        plate.fill();
        let edge = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            theme::inset(bounds, 0.5),
            PANEL_RADIUS,
            PANEL_RADIUS,
        );
        edge.setLineWidth(1.0);
        theme.hairline().setStroke();
        edge.stroke();

        let (name, version) = split_title(&content.title);
        theme::orb(rect(16.0, 14.0, 32.0, 32.0), color, name, 0.6, true);
        theme::write(
            &clipped(name, 22),
            60.0,
            if version.is_empty() { 21.0 } else { 13.0 },
            &theme::font(14.0, Weight::Semibold, false),
            &theme.text(),
        );
        theme::write(
            version,
            60.0,
            32.0,
            &theme::font(11.5, Weight::Regular, false),
            &theme.secondary(),
        );

        let notices = content.notices.len();
        for (index, notice) in content.notices.iter().enumerate() {
            let y = HEADER + (index as f64) * NOTICE;
            let dot = NSBezierPath::bezierPathWithOvalInRect(rect(19.0, y + 7.0, 6.0, 6.0));
            theme::with_glow(theme::WARN, 0.8, 4.0, || {
                theme::solid(theme::WARN, 1.0).setFill();
                dot.fill();
            });
            theme::write(
                &clipped(&notice.short, 38),
                33.0,
                y + 2.0,
                &theme::font(12.0, Weight::Medium, false),
                &theme::solid(
                    theme::shade(theme::WARN, if theme.dark { 0.15 } else { -0.35 }),
                    1.0,
                ),
            );
        }
        theme.hairline().setFill();
        NSBezierPath::fillRect(rect(
            14.0,
            rows_top(notices) - GAP / 2.0,
            PANEL_WIDTH - 28.0,
            1.0,
        ));

        for (row, (choice, title)) in ROWS.iter().enumerate() {
            let area = row_rect(notices, row);
            let usable = row == 0 || content.borders_allowed;
            let hover = ivars.hover.get() == Some(row);
            if hover {
                // 鼠标停着的那一行：垫一层这个 profile 的颜色，外面一圈柔光。
                let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, 8.0, 8.0);
                theme::with_glow(color, 0.45, 9.0, || {
                    theme::solid(color, if theme.dark { 0.30 } else { 0.22 }).setFill();
                    path.fill();
                });
            }
            let ink = if usable {
                theme.text()
            } else {
                theme.tertiary()
            };
            theme::write(
                title,
                area.origin.x + 12.0,
                area.origin.y + 7.5,
                &theme::font(13.0, Weight::Medium, false),
                &ink,
            );
            let on = match choice {
                Choice::Front => None,
                Choice::Border => Some(content.border),
                Choice::Label => Some(content.label),
            };
            if let Some(on) = on {
                theme::switch(
                    rect(
                        area.origin.x + area.size.width - 42.0,
                        area.origin.y + 7.0,
                        30.0,
                        18.0,
                    ),
                    on,
                    color,
                    &theme,
                    usable,
                );
            }
        }
    }
}

/// 新系统上菜单栏项画在别的进程里，所以点它的那一下既会作为“别处的点击”报给全局监听，
/// 又会作为按钮动作送到我们这里，谁先到不一定。两件事隔得比这还近，就当是同一下点击。
const SAME_CLICK: Duration = Duration::from_millis(300);

fn recent(at: Option<Instant>) -> bool {
    at.is_some_and(|at| at.elapsed() < SAME_CLICK)
}

/// 弹出来的那块面板：一个不抢焦点的小窗口，底下是系统的毛玻璃，上面是自己画的内容。
struct Panel {
    window: Retained<NSPanel>,
    face: Retained<Face>,
    /// 面板开着的时候，盯着“在别处点了一下”的那个监视器。
    watch: RefCell<Option<Retained<AnyObject>>>,
    /// 刚摆出来的时刻、刚被“在别处点了一下”收起来的时刻。见 `SAME_CLICK`。
    opened: Cell<Option<Instant>>,
    dismissed: Cell<Option<Instant>>,
    /// 半透明程度记在哪个根目录下面。
    root: Option<PathBuf>,
}

impl Panel {
    fn new(mtm: MainThreadMarker, root: Option<PathBuf>) -> Rc<Self> {
        let frame = rect(0.0, 0.0, PANEL_WIDTH, panel_height(0));
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            true,
        );
        // SAFETY: 窗口由这个结构留着，不要它被关掉时自己释放。
        unsafe { window.setReleasedWhenClosed(false) };
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));
        window.setHasShadow(true);
        window.setLevel(NSPopUpMenuWindowLevel);
        window.setHidesOnDeactivate(false);
        // 哪个桌面上、别的应用全屏的时候，都要弹得出来。
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient,
        );
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        let glass: Retained<NSVisualEffectView> =
            unsafe { msg_send![NSVisualEffectView::alloc(mtm), initWithFrame: frame] };
        glass.setMaterial(NSVisualEffectMaterial::Menu);
        glass.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        glass.setState(NSVisualEffectState::Active);
        glass.setWantsLayer(true);
        // SAFETY: 要了图层之后 `layer` 返回一个 CALayer（或者空）；下面两个是它的属性设置方法，
        // 参数类型（CGFloat、BOOL）和声明一致。
        unsafe {
            let layer: Option<Retained<AnyObject>> = msg_send![&*glass, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setCornerRadius: PANEL_RADIUS];
                let _: () = msg_send![&*layer, setMasksToBounds: true];
            }
        }
        glass.setAutoresizingMask(
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        window.setContentView(Some(&glass));
        let face = Face::new(mtm);
        face.setAutoresizingMask(
            objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        glass.addSubview(&face);
        Rc::new(Self {
            window,
            face,
            watch: RefCell::new(None),
            opened: Cell::new(None),
            dismissed: Cell::new(None),
            root,
        })
    }

    fn is_open(&self) -> bool {
        self.window.isVisible()
    }

    /// 点菜单栏项时该做什么：开着就收；刚被同一下点击收掉的，就别再摆出来。
    fn wants_open(&self) -> bool {
        if self.is_open() {
            self.close();
            return false;
        }
        !recent(self.dismissed.take())
    }

    /// 摆到菜单栏项的正下方。`anchor` 是菜单栏项在屏幕上的位置，`screen` 是那块屏幕能用的范围。
    fn open(self: &Rc<Self>, anchor: NSRect, screen: Option<NSRect>) {
        if let Some(root) = &self.root {
            self.face.ivars().opacity.set(theme::load_opacity(root));
        }
        let height = panel_height(self.face.notices());
        let mut x = anchor.origin.x;
        if let Some(screen) = screen {
            let right = screen.origin.x + screen.size.width - 8.0;
            x = x.min(right - PANEL_WIDTH).max(screen.origin.x + 8.0);
        }
        let frame = rect(x, anchor.origin.y - DROP - height, PANEL_WIDTH, height);
        self.window.setFrame_display(frame, true);
        self.face.ivars().hover.set(None);
        self.face.setNeedsDisplay(true);
        self.window.orderFrontRegardless();
        self.opened.set(Some(Instant::now()));

        // 在别处（别的应用、桌面、别人的菜单栏项）点了一下：收起来，和菜单一样。
        // 点面板自己不会走到这里；点我们的菜单栏项却会（见 `SAME_CLICK`）。
        if self.watch.borrow().is_none() {
            let me = Rc::downgrade(self);
            let block = RcBlock::new(move |_: NonNull<NSEvent>| {
                if let Some(me) = me.upgrade() {
                    // 就是把面板点出来的那一下：不算“在别处点”。
                    if !recent(me.opened.get()) {
                        me.dismissed.set(Some(Instant::now()));
                        me.close();
                    }
                }
            });
            let mask = NSEventMask::LeftMouseDown
                | NSEventMask::RightMouseDown
                | NSEventMask::OtherMouseDown;
            *self.watch.borrow_mut() =
                NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &block);
        }
    }

    fn close(&self) {
        if let Some(watch) = self.watch.borrow_mut().take() {
            // SAFETY: 这是 `addGlobalMonitor…` 刚才给的那个对象，只摘一次。
            unsafe { NSEvent::removeMonitor(&watch) };
        }
        self.window.orderOut(None);
    }
}

struct HandlerIvars {
    /// 点了菜单栏项。
    toggle: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: NSObject 可以被子类化；这个类只多了一个方法，不实现 `Drop`。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HandlerIvars]
    struct Handler;

    impl Handler {
        #[unsafe(method(toggle:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            (self.ivars().toggle)();
        }
    }
);

impl Handler {
    fn new(mtm: MainThreadMarker, toggle: Box<dyn Fn()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars { toggle });
        // SAFETY: `init` 是 NSObject 的指定初始化方法。
        unsafe { msg_send![super(this), init] }
    }
}

/// 画徽标：带颜色的圆点（渐变、上沿一道高光），中间一个字符（可以没有）；`attention` 时右上角多一个红点。
fn badge(letter: &str, color: Color, attention: bool) -> Retained<NSImage> {
    let letter = letter.to_owned();
    let block = RcBlock::new(move |area: NSRect| -> Bool {
        // 图可能被放大着画（探测用），所以尺寸都按这张图现在的大小算。
        let unit = area.size.width / BADGE;
        let inset = (BADGE - DISC) / 2.0 * unit;
        theme::orb(
            rect(
                area.origin.x + inset,
                area.origin.y + inset,
                DISC * unit,
                DISC * unit,
            ),
            color,
            &letter,
            0.0,
            false,
        );
        if attention {
            let dot = DOT * unit;
            let corner = NSPoint::new(
                area.origin.x + area.size.width - dot - 0.5 * unit,
                area.origin.y + area.size.height - dot - 0.5 * unit,
            );
            // 先垫一圈白的，红点压在什么颜色的圆点上都分得清。
            NSColor::whiteColor().setFill();
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(corner.x - unit, corner.y - unit),
                NSSize::new(dot + 2.0 * unit, dot + 2.0 * unit),
            ))
            .fill();
            NSColor::systemRedColor().setFill();
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(corner, NSSize::new(dot, dot)))
                .fill();
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(BADGE, BADGE), false, &block)
}

/// 把一排徽标放大画在一张图上，上半张垫浅色菜单栏的底、下半张垫深色的，每个徽标再画一个带红点的。
/// 探测用：不需要屏幕亮着就能看徽标在两种菜单栏上长什么样。返回 TIFF 数据。
pub fn sample_sheet(
    samples: &[(String, Color)],
    scale: f64,
) -> Option<Retained<objc2_foundation::NSData>> {
    let cell = (BADGE + 8.0) * scale;
    let width = cell * (samples.len() as f64) * 2.0;
    let samples = samples.to_vec();
    let block = RcBlock::new(move |area: NSRect| -> Bool {
        for (row, shade) in [(0.0, 0.16), (1.0, 0.93)] {
            NSColor::colorWithSRGBRed_green_blue_alpha(shade, shade, shade, 1.0).setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(area.origin.x, area.origin.y + row * cell),
                NSSize::new(area.size.width, cell),
            ));
            for (index, (letter, color)) in samples.iter().enumerate() {
                for (slot, attention) in [(0.0, false), (1.0, true)] {
                    let at = NSPoint::new(
                        area.origin.x + ((index as f64) * 2.0 + slot) * cell + 4.0 * scale,
                        area.origin.y + row * cell + 4.0 * scale,
                    );
                    badge(letter, *color, attention)
                        .drawInRect(NSRect::new(at, NSSize::new(BADGE * scale, BADGE * scale)));
                }
            }
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(width, cell * 2.0), false, &block)
        .TIFFRepresentation()
}

/// 不弹出来，把面板画成一张 PNG。探测用。
pub fn render_panel(
    mtm: MainThreadMarker,
    dark: bool,
    out: &std::path::Path,
) -> Result<(), String> {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    };
    let panel = Panel::new(mtm, None);
    let content = Content {
        title: "work · Claude 18.19841.1".to_owned(),
        notices: vec![Notice::new(
            "Claude 18.20000.0 is installed; reopen this profile to use it (running 18.19841.1)",
        )],
        border: true,
        label: false,
        borders_allowed: true,
    };
    let height = panel_height(content.notices.len());
    panel
        .window
        .setFrame_display(rect(0.0, 0.0, PANEL_WIDTH, height), false);
    let face = &panel.face;
    face.ivars().color.set(crate::look::PALETTE[1].1);
    face.ivars().hover.set(Some(0));
    *face.ivars().content.borrow_mut() = Some(content);
    // SAFETY: AppKit 导出的两个常量，进程存续期间一直有效。
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name).ok_or("没有这个外观")?;
    panel.window.setAppearance(Some(&appearance));
    super::write_png(face, if dark { 0.30 } else { 0.80 }, out)
}

pub struct Status {
    mtm: MainThreadMarker,
    item: Retained<NSStatusItem>,
    panel: Rc<Panel>,
    /// 菜单栏项的点击发给它。留着它，它才活着。
    _handler: Retained<Handler>,
    letter: String,
    /// 徽标现在画的是什么。没变就不重画。
    drawn: Cell<Option<(Color, bool)>>,
}

impl Status {
    /// 在菜单栏放一项。`opening` 在面板每次要打开之前被调一次，`chosen` 在点了某一项之后被调。
    ///
    /// `key` 用来让系统分开记每个 profile 的这一项被拖到了菜单栏的哪里。
    /// `root` 是我们的根目录：面板有多透明记在它下面；没有就用默认的。
    pub fn new(
        mtm: MainThreadMarker,
        letter: String,
        key: &str,
        root: Option<PathBuf>,
        opening: impl Fn() + 'static,
        chosen: impl Fn(Choice) + 'static,
    ) -> Self {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setAutosaveName(Some(&NSString::from_str(key)));
        let panel = Panel::new(mtm, root);
        // 点了一项：先收面板，再告诉叠加层。
        let closing = Rc::downgrade(&panel);
        *panel.face.ivars().picked.borrow_mut() = Some(Box::new(move |choice| {
            if let Some(panel) = closing.upgrade() {
                panel.close();
            }
            chosen(choice);
        }));

        let button = item.button(mtm);
        let toggled = Rc::downgrade(&panel);
        let anchor = button.clone();
        let handler = Handler::new(
            mtm,
            Box::new(move || {
                let Some(panel) = toggled.upgrade() else {
                    return;
                };
                if !panel.wants_open() {
                    return;
                }
                // 先让叠加层把内容算好交过来，再摆出来。
                opening();
                let window = anchor.as_ref().and_then(|button| button.window());
                if let Some(window) = window {
                    let screen = window.screen().map(|screen| screen.visibleFrame());
                    panel.open(window.frame(), screen);
                }
            }),
        );
        if let Some(button) = &button {
            let target: &AnyObject = &handler;
            // SAFETY: 目标对象由这个结构留着，和菜单栏项活得一样久；它实现了这个选择器，参数是一个对象。
            unsafe {
                button.setTarget(Some(target));
                button.setAction(Some(sel!(toggle:)));
            }
        }
        Self {
            mtm,
            item,
            panel,
            _handler: handler,
            letter,
            drawn: Cell::new(None),
        }
    }

    pub fn show(&self, visible: bool) {
        if self.item.isVisible() != visible {
            self.item.setVisible(visible);
        }
        if !visible {
            self.panel.close();
        }
    }

    /// 徽标用什么颜色、要不要“有事要看”的红点。面板里的光和开关也跟着这个颜色走。
    pub fn badge(&self, color: Color, attention: bool) {
        self.panel.face.ivars().color.set(color);
        if self.drawn.replace(Some((color, attention))) == Some((color, attention)) {
            return;
        }
        if let Some(button) = self.item.button(self.mtm) {
            button.setImage(Some(&badge(&self.letter, color, attention)));
        }
    }

    /// 面板里该写什么。开着的话当场换上。
    pub fn fill(&self, content: &Content) {
        let face = &self.panel.face;
        if face.ivars().content.borrow().as_ref() == Some(content) {
            return;
        }
        let tips: Vec<&str> = content
            .notices
            .iter()
            .map(|notice| notice.full.as_str())
            .collect();
        face.setToolTip(
            if tips.is_empty() {
                None
            } else {
                Some(NSString::from_str(&tips.join("\n\n")))
            }
            .as_deref(),
        );
        let resized = face.notices() != content.notices.len();
        *face.ivars().content.borrow_mut() = Some(content.clone());
        face.setNeedsDisplay(true);
        // 开着的时候提示的条数变了：收起来，下次打开就是新的高度。
        if resized && self.panel.is_open() {
            self.panel.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_is_cut_at_the_first_bracket() {
        let notice = Notice::new("关闭自更新失效：副本自己变新了（我们克隆的是 1，现在是 2）");
        assert_eq!(notice.short, "关闭自更新失效：副本自己变新了");
        assert!(notice.full.ends_with("现在是 2）"));
        let english = Notice::new("The copy was replaced (cloned 1, now 2)");
        assert_eq!(english.short, "The copy was replaced");
        let plain = Notice::new("没有括号的一句话");
        assert_eq!(plain.short, plain.full);
    }

    #[test]
    fn a_click_lands_on_the_row_under_it() {
        let at = |y: f64| NSPoint::new(40.0, y);
        assert_eq!(row_at(0, at(rows_top(0) + 4.0)), Some(0));
        assert_eq!(row_at(0, at(rows_top(0) + ROW + 4.0)), Some(1));
        assert_eq!(row_at(0, at(rows_top(0) + 2.0 * ROW + 4.0)), Some(2));
        // 头上那一段和最底下的留白都点不着东西。
        assert_eq!(row_at(0, at(20.0)), None);
        assert_eq!(row_at(0, at(panel_height(0) - 1.0)), None);
        // 有提示的时候，那三行整体往下挪。
        assert_eq!(row_at(2, at(rows_top(0) + 4.0)), None);
        assert_eq!(row_at(2, at(rows_top(2) + 4.0)), Some(0));
        assert!(panel_height(2) > panel_height(0));
    }

    #[test]
    fn the_title_splits_into_name_and_version() {
        assert_eq!(split_title("work · Claude 1.2"), ("work", "Claude 1.2"));
        assert_eq!(split_title("a · b · Claude 1.2"), ("a · b", "Claude 1.2"));
        assert_eq!(split_title("work"), ("work", ""));
    }

    #[test]
    fn long_text_is_clipped_with_an_ellipsis() {
        assert_eq!(clipped("short", 10), "short");
        assert_eq!(clipped("abcdefghij", 6), "abcde…");
    }
}
