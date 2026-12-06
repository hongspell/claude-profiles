//! 菜单栏项：一个带颜色的小圆点，上面是 profile 名字里的第一个英文字母或数字（没有就空着）；
//! 点一下，下面弹出一块自己画的半透明面板（不是系统菜单：系统菜单的长相和透明度都改不了）。
//!
//! 面板里有：这是哪个 profile、它的 Claude 是哪个版本；需要人知道的事（关闭自更新失效的告警、
//! 原版已经是新版本、边框因为窗口太多被停用）；把它的 Claude 切到前台；边框和名字标签的开关。
//! 面板里的字都是英文；它有多透明跟着管理窗口里调的那个设置走。
//!
//! 面板里能点的三行是真的按钮：鼠标停上去、键盘的上下键走到它，它就亮；回车或空格等于点它，Esc 收起面板；
//! 读屏的人听得到每一行和上面的字。面板出来和收起各有一小段淡入淡出（系统开了“减少动态效果”就没有）。
//!
//! 这里只管“画成什么样、点了什么”。面板里该写什么由叠加层现算了交过来（[`Content`]），
//! 点了哪一项也只是告诉它（[`Choice`]）。面板窗口只建一个，之后只是摆出来和收起来。

use std::cell::{Cell, RefCell};
use std::path::Path;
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
    NSApplication, NSBackingStoreType, NSBezierPath, NSButton, NSColor, NSEvent, NSEventMask,
    NSEventModifierFlags, NSEventType, NSImage, NSPanel, NSPopUpMenuWindowLevel, NSResponder,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use super::glow::{GlowButton, Kind};
use super::theme::{self, Access, Theme, Tween, Weight, rect};
use crate::look::Color;

/// 徽标那张图的边长。
const BADGE: f64 = 18.0;
/// 图标里那个圆角框有多高。比图矮一截，和系统自己的菜单栏图标差不多大。
const DISC: f64 = 14.0;
/// 右上角“有事要看”的小圆点的直径。
const DOT: f64 = 6.0;

/// 面板的宽度、圆角，和里面各段的高度。
const PANEL_WIDTH: f64 = 272.0;
const PANEL_RADIUS: f64 = 14.0;
const HEADER: f64 = 52.0;
const NOTICE: f64 = 22.0;
const ROW: f64 = 32.0;
/// 一个账号占的那一行有多高（名字一行，下面一行小字）。
const ACCOUNT: f64 = 40.0;
/// 账号行的 tag 从这里起，和下面那几行的分开。
const ACCOUNT_TAG: isize = 100;
const GAP: f64 = 9.0;
/// 面板离菜单栏多远。
const DROP: f64 = 6.0;
/// 面板淡入、淡出各用多久，过渡的时候多久画一帧。
const FADE_SECS: f64 = 0.12;
const FRAME_SECS: f64 = 1.0 / 60.0;
/// 键盘上的几个键。
const KEY_RETURN: u16 = 36;
const KEY_TAB: u16 = 48;
const KEY_ESCAPE: u16 = 53;
const KEY_ENTER: u16 = 76;
const KEY_DOWN: u16 = 125;
const KEY_UP: u16 = 126;

/// 菜单里点了哪一项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// 把这个 profile 的 Claude 切到前台。
    Front,
    /// 开关边框。
    Border,
    /// 开关名字标签。
    Label,
    /// 打开管理窗口，选中这个 profile。
    Manage,
    /// 退出这个 profile 的 Claude。
    Quit,
    /// 切到第几个账号（[`Content::accounts`] 里的下标）：在运行就切到前台，没在运行就启动。
    Switch(usize),
}

/// 面板里的一个账号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub color: Color,
    pub running: bool,
    /// 两个额度各用了多少，已经写成给人看的样子。没数就是空的。
    pub used: String,
    /// 下面那行小字：多久后重置（或者早多久用完）、这份数多旧。
    pub detail: String,
    /// 照现在的速度撑不到重置。
    pub early: bool,
    /// 余量最多的那个。
    pub best: bool,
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
    /// 把它切到前台的全局快捷键，写成符号（`⌃⌥1`）。没设就是空的。
    pub shortcut: String,
    /// 所有账号，连这个自己。菜单栏上只有一个图标，点开要看得到每一个。
    pub accounts: Vec<Account>,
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

/// 面板里能点的几行，从上到下。前三行管这个窗口，后两行（隔一道线）是去管理窗口和退出。
const ROWS: [(Choice, &str); 5] = [
    (Choice::Front, "Bring to Front"),
    (Choice::Border, "Window border"),
    (Choice::Label, "Name label"),
    (Choice::Manage, "Open Claude Profiles…"),
    (Choice::Quit, "Quit"),
];
/// 第二组从第几行开始。
const SECOND_GROUP: usize = 3;

/// 第几行（能点的那几行）在面板里的位置。`notices` 是上面有几条提示，`accounts` 是有几个账号。
fn row_rect(notices: usize, accounts: usize, row: usize) -> NSRect {
    let gap = if row >= SECOND_GROUP { GAP } else { 0.0 };
    rect(
        6.0,
        rows_top(notices, accounts) + (row as f64) * ROW + gap,
        PANEL_WIDTH - 12.0,
        ROW - 2.0,
    )
}

/// 账号那一段从哪开始。
fn accounts_top(notices: usize) -> f64 {
    let notes = if notices > 0 {
        (notices as f64) * NOTICE + 6.0
    } else {
        0.0
    };
    HEADER + notes + GAP
}

/// 第几个账号那一行的位置。
fn account_rect(notices: usize, index: usize) -> NSRect {
    rect(
        6.0,
        accounts_top(notices) + (index as f64) * ACCOUNT,
        PANEL_WIDTH - 12.0,
        ACCOUNT - 2.0,
    )
}

fn rows_top(notices: usize, accounts: usize) -> f64 {
    let list = if accounts > 0 {
        (accounts as f64) * ACCOUNT + GAP
    } else {
        0.0
    };
    accounts_top(notices) + list
}

fn panel_height(notices: usize, accounts: usize) -> f64 {
    rows_top(notices, accounts) + (ROWS.len() as f64) * ROW + GAP + 6.0
}

/// 键盘的上、下键从当前行（可以没有）走一步，落到哪一行。不能点的行跳过，到头了转回另一头。
fn next_row(current: Option<usize>, step: isize, usable: &[bool]) -> Option<usize> {
    let count = usable.len() as isize;
    // 还没有当前行：往下是第一行，往上是最后一行。
    let start = match (current, step >= 0) {
        (Some(row), _) => row as isize,
        (None, true) => -1,
        (None, false) => count,
    };
    (1..=count)
        .map(|hop| (start + step.signum() * hop).rem_euclid(count) as usize)
        .find(|row| usable[*row])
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
    color: Cell<Color>,
    /// 能点的那几行，从上到下。
    rows: RefCell<Vec<Retained<GlowButton>>>,
    /// 账号那几行。只增不减：账号少了，多出来的藏起来。
    accounts: RefCell<Vec<Retained<GlowButton>>>,
    /// 点了哪一项告诉谁。面板先建，知道该告诉谁在后，所以先空着。
    picked: RefCell<Option<Picked>>,
    /// 按了 Esc：收起面板。也是后来才知道该叫谁。
    dismiss: RefCell<Option<Box<dyn Fn()>>>,
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只多了画图、收键盘和接按钮动作的方法，不实现 `Drop`。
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

        // 没有哪一行是当前行的时候，键盘焦点就在它身上。
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 当前行不认识的键也会顺着传到这里：上下键换行，回车点它，Esc 收起。别的键不理，也不响。
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            self.key(event.keyCode());
        }

        // 某一行被点了（鼠标、空格、读屏的“按下”都走这里）。是第几行记在它的 tag 里。
        #[unsafe(method(pick:))]
        fn pick(&self, sender: Option<&AnyObject>) {
            let row = sender
                .and_then(|sender| sender.downcast_ref::<NSButton>())
                .and_then(|button| usize::try_from(button.tag()).ok());
            let account = sender
                .and_then(|sender| sender.downcast_ref::<NSButton>())
                .and_then(|button| usize::try_from(button.tag() - ACCOUNT_TAG).ok());
            let choice = match (account, row.and_then(|row| ROWS.get(row))) {
                (Some(index), _) => Choice::Switch(index),
                (None, Some((choice, _))) => *choice,
                (None, None) => return,
            };
            let choice = &choice;
            // 先把回调拿出来再调：它会回头来收面板、改内容。
            let picked = self.ivars().picked.borrow_mut().take();
            if let Some(picked) = picked {
                picked(*choice);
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
            color: Cell::new(theme::ACCENT),
            rows: RefCell::new(Vec::new()),
            accounts: RefCell::new(Vec::new()),
            picked: RefCell::new(None),
            dismiss: RefCell::new(None),
        });
        let frame = rect(0.0, 0.0, PANEL_WIDTH, panel_height(0, 0));
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let target: &AnyObject = &this;
        let rows = ROWS
            .iter()
            .enumerate()
            .map(|(row, (choice, title))| {
                let button = GlowButton::new(
                    mtm,
                    title,
                    Kind::MenuRow,
                    row_rect(0, 0, row),
                    target,
                    sel!(pick:),
                );
                button.setTag(row as isize);
                button.set_toggle(matches!(choice, Choice::Border | Choice::Label));
                button.set_grave(*choice == Choice::Quit);
                this.addSubview(&button);
                button
            })
            .collect();
        *this.ivars().rows.borrow_mut() = rows;
        this
    }

    /// 上面有几条提示、有几个账号：面板多高、各行在哪都看这两个数。
    fn shape(&self) -> (usize, usize) {
        self.ivars()
            .content
            .borrow()
            .as_ref()
            .map_or((0, 0), |content| {
                (content.notices.len(), content.accounts.len())
            })
    }

    /// 让那三行对上现在的内容：位置（上面有几条提示）、颜色、开关开没开、能不能点。
    fn sync(&self) {
        let ivars = self.ivars();
        let content = ivars.content.borrow();
        let Some(content) = content.as_ref() else {
            return;
        };
        let notices = content.notices.len();
        let count = content.accounts.len();
        {
            let mut accounts = ivars.accounts.borrow_mut();
            let target: &AnyObject = self;
            while accounts.len() < count {
                let index = accounts.len();
                let button = GlowButton::new(
                    self.mtm(),
                    "",
                    Kind::MenuRow,
                    account_rect(notices, index),
                    target,
                    sel!(pick:),
                );
                button.setTag(ACCOUNT_TAG + index as isize);
                button.set_face(true);
                self.addSubview(&button);
                accounts.push(button);
            }
            for (index, button) in accounts.iter().enumerate() {
                let Some(account) = content.accounts.get(index) else {
                    button.setHidden(true);
                    continue;
                };
                button.setHidden(false);
                button.place(account_rect(notices, index));
                button.set_name(&account.name);
                button.set_tint(account.color);
                button.set_live(account.running);
                button.set_hint(&account.used);
                button.set_detail(if account.used.is_empty() {
                    "No data yet"
                } else {
                    &account.detail
                });
                button.set_strong(account.best);
                button.set_grave(account.early);
                let mut said = account.name.clone();
                if account.running {
                    said.push_str(", running");
                }
                if !account.used.is_empty() {
                    said = format!("{said}, {}, {}", account.used, account.detail);
                }
                if account.best {
                    said.push_str(", most headroom");
                }
                button.describe(&said);
            }
        }
        for (row, button) in ivars.rows.borrow().iter().enumerate() {
            button.place(row_rect(notices, count, row));
            button.set_tint(ivars.color.get());
            let (on, usable) = match ROWS[row].0 {
                Choice::Front => {
                    button.set_hint(&content.shortcut);
                    (false, true)
                }
                Choice::Manage => (false, true),
                Choice::Border => (content.border, content.borders_allowed),
                Choice::Label => (content.label, content.borders_allowed),
                // 账号那几行不在这张表里。
                Choice::Switch(_) => (false, true),
                Choice::Quit => {
                    // 写清楚退出的是谁：菜单栏上可能同时有好几个 profile 的图标。
                    let (name, _) = split_title(&content.title);
                    button.set_name(&format!("Quit {}", clipped(name, 20)));
                    (false, true)
                }
            };
            button.set_on(on);
            if button.isEnabled() != usable {
                button.setEnabled(usable);
                NSView::setNeedsDisplay(button, true);
            }
        }
        self.speak(content);
    }

    /// 告诉辅助功能面板里有什么：上面画出来的字，加上那三行按钮。
    fn speak(&self, content: &Content) {
        let (name, version) = split_title(&content.title);
        let mut said = vec![(name.to_owned(), rect(52.0, 10.0, PANEL_WIDTH - 68.0, 18.0))];
        if !version.is_empty() {
            said.push((
                version.to_owned(),
                rect(52.0, 28.0, PANEL_WIDTH - 68.0, 16.0),
            ));
        }
        for (index, notice) in content.notices.iter().enumerate() {
            said.push((
                notice.full.clone(),
                rect(
                    16.0,
                    HEADER + (index as f64) * NOTICE,
                    PANEL_WIDTH - 32.0,
                    NOTICE,
                ),
            ));
        }
        super::ax::describe(self, &said, false);
    }

    /// 键盘走得到的行，从上到下：先是账号，再是下面那几行。
    fn stops(&self) -> Vec<Retained<GlowButton>> {
        let ivars = self.ivars();
        let accounts = ivars.accounts.borrow();
        accounts
            .iter()
            .filter(|button| !button.isHidden())
            .chain(ivars.rows.borrow().iter())
            .cloned()
            .collect()
    }

    /// 键盘焦点现在在第几行上（不在行上就是没有）。
    fn current(&self) -> Option<usize> {
        self.stops().iter().position(|row| row.focused())
    }

    /// 按了一个键。
    fn key(&self, code: u16) {
        let rows = self.stops();
        let step = match code {
            KEY_DOWN | KEY_TAB => 1,
            KEY_UP => -1,
            KEY_RETURN | KEY_ENTER => {
                if let Some(row) = self.current().and_then(|row| rows.get(row)) {
                    // SAFETY: 在主线程上，发送者传空是允许的。
                    unsafe { row.performClick(None) };
                }
                return;
            }
            KEY_ESCAPE => {
                // 先拿出来再调：它会回头来收面板。
                let dismiss = self.ivars().dismiss.borrow_mut().take();
                if let Some(dismiss) = dismiss {
                    dismiss();
                    let mut slot = self.ivars().dismiss.borrow_mut();
                    if slot.is_none() {
                        *slot = Some(dismiss);
                    }
                }
                return;
            }
            _ => return,
        };
        let usable: Vec<bool> = rows.iter().map(|row| row.isEnabled()).collect();
        let next = next_row(self.current(), step, &usable).and_then(|row| rows.get(row));
        if let (Some(next), Some(window)) = (next, self.window()) {
            window.makeFirstResponder(Some(next));
        }
    }

    fn draw(&self) {
        let ivars = self.ivars();
        let content = ivars.content.borrow();
        let Some(content) = content.as_ref() else {
            return;
        };
        let theme = Theme::of(self);
        let color = ivars.color.get();
        let bounds = self.bounds();
        // 一块比窗口亮一点的不透明的面，一圈细边。
        theme.raised().setFill();
        theme::rounded(bounds, PANEL_RADIUS).fill();
        let edge = theme::rounded(theme::inset(bounds, 0.5), PANEL_RADIUS - 0.5);
        edge.setLineWidth(1.0);
        theme.edge().setStroke();
        edge.stroke();

        let (name, version) = split_title(&content.title);
        theme::avatar(rect(14.0, 12.0, 28.0, 28.0), color, name);
        theme::write(
            &clipped(name, 22),
            52.0,
            if version.is_empty() { 18.0 } else { 10.0 },
            &theme::font(13.0, Weight::Semibold, false),
            &theme.text(),
        );
        theme::write(
            version,
            52.0,
            28.5,
            &theme::mono(10.5, Weight::Regular),
            &theme.tertiary(),
        );

        let notices = content.notices.len();
        for (index, notice) in content.notices.iter().enumerate() {
            let y = HEADER + (index as f64) * NOTICE;
            let dot = NSBezierPath::bezierPathWithOvalInRect(rect(19.0, y + 7.0, 6.0, 6.0));
            theme.tone(theme::WARN).setFill();
            dot.fill();
            theme::write(
                &clipped(&notice.short, 38),
                33.0,
                y + 2.0,
                &theme::font(12.0, Weight::Medium, false),
                &theme.tone(theme::WARN),
            );
        }
        let accounts = content.accounts.len();
        theme.hairline().setFill();
        let mut lines = vec![
            rows_top(notices, accounts) - GAP / 2.0,
            rows_top(notices, accounts) + (SECOND_GROUP as f64) * ROW + GAP / 2.0 - 1.0,
        ];
        if accounts > 0 {
            lines.push(accounts_top(notices) - GAP / 2.0);
        }
        for y in lines {
            NSBezierPath::fillRect(rect(14.0, y, PANEL_WIDTH - 28.0, 1.0));
        }
    }
}

define_class!(
    // SAFETY: NSPanel 可以被子类化；这个类只改了“能不能当键盘窗口”的回答，不实现 `Drop`。
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct KeyPanel;

    impl KeyPanel {
        // 没有标题栏的窗口默认收不到键盘；面板要收上下键、回车和 Esc。
        // 它不激活我们这个进程（不抢别人的前台），只是开着的这一会儿键盘归它，和系统菜单一样。
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }
    }
);

/// 新系统上菜单栏项画在别的进程里，所以点它的那一下既会作为“别处的点击”报给全局监听，
/// 又会作为按钮动作送到我们这里，谁先到不一定。两件事隔得比这还近，就当是同一下点击。
const SAME_CLICK: Duration = Duration::from_millis(300);

fn recent(at: Option<Instant>) -> bool {
    at.is_some_and(|at| at.elapsed() < SAME_CLICK)
}

/// 弹出来的那块面板：一个不抢焦点的小窗口，底下是系统的毛玻璃，上面是自己画的内容。
struct Panel {
    window: Retained<KeyPanel>,
    face: Retained<Face>,
    /// 是不是摆出来了。淡出的那一小会儿窗口还看得见，但已经算收起了。
    shown: Cell<bool>,
    /// 面板有多不透明：0 是看不见，1 是完全出来了。
    alpha: Tween,
    /// 是不是正在一帧一帧地淡入淡出。
    fading: Cell<bool>,
    /// 面板开着的时候，盯着“在别处点了一下”的那个监视器。
    watch: RefCell<Option<Retained<AnyObject>>>,
    /// 刚摆出来的时刻、刚被“在别处点了一下”收起来的时刻。见 `SAME_CLICK`。
    opened: Cell<Option<Instant>>,
    dismissed: Cell<Option<Instant>>,
}

impl Panel {
    fn new(mtm: MainThreadMarker) -> Rc<Self> {
        let frame = rect(0.0, 0.0, PANEL_WIDTH, panel_height(0, 0));
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        // SAFETY: NSPanel（继承自 NSWindow）的指定初始化方法，四个参数的类型和声明一致。
        let window: Retained<KeyPanel> = unsafe {
            msg_send![
                super(KeyPanel::alloc(mtm).set_ivars(())),
                initWithContentRect: frame,
                styleMask: style,
                backing: NSBackingStoreType::Buffered,
                defer: true,
            ]
        };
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
        let face = Face::new(mtm);
        window.setContentView(Some(&face));
        Rc::new(Self {
            window,
            face,
            shown: Cell::new(false),
            alpha: Tween::new(0.0, FADE_SECS),
            fading: Cell::new(false),
            watch: RefCell::new(None),
            opened: Cell::new(None),
            dismissed: Cell::new(None),
        })
    }

    fn is_open(&self) -> bool {
        self.shown.get()
    }

    /// 往完全出来（1）或者看不见（0）过渡；看不见了才真的把窗口拿走。
    fn fade(self: &Rc<Self>, to: f64) {
        self.alpha.aim(to, Access::now().still);
        if !self.fading.replace(true) {
            self.step();
        }
    }

    fn step(self: &Rc<Self>) {
        self.window.setAlphaValue(self.alpha.value());
        if self.alpha.moving() {
            let me = Rc::downgrade(self);
            let _ = super::after(FRAME_SECS, move || {
                if let Some(me) = me.upgrade() {
                    me.step();
                }
            });
            return;
        }
        self.fading.set(false);
        if self.alpha.target() <= 0.0 {
            self.window.orderOut(None);
        }
    }

    /// 点菜单栏项时该做什么：开着就收；刚被同一下点击收掉的，就别再摆出来。
    fn wants_open(self: &Rc<Self>) -> bool {
        if self.is_open() {
            self.close();
            return false;
        }
        !recent(self.dismissed.take())
    }

    /// 摆到菜单栏项的正下方。`anchor` 是菜单栏项在屏幕上的位置，`screen` 是那块屏幕能用的范围。
    fn open(self: &Rc<Self>, anchor: NSRect, screen: Option<NSRect>) {
        let (notices, accounts) = self.face.shape();
        let height = panel_height(notices, accounts);
        let mut x = anchor.origin.x;
        if let Some(screen) = screen {
            let right = screen.origin.x + screen.size.width - 8.0;
            x = x.min(right - PANEL_WIDTH).max(screen.origin.x + 8.0);
        }
        let frame = rect(x, anchor.origin.y - DROP - height, PANEL_WIDTH, height);
        self.window.setFrame_display(frame, true);
        self.face.setNeedsDisplay(true);
        self.window.orderFrontRegardless();
        // 键盘归它；刚出来的时候没有哪一行是当前行，按上下键才有。
        self.window.makeKeyWindow();
        self.window.makeFirstResponder(Some(&self.face));
        self.shown.set(true);
        self.fade(1.0);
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

    fn close(self: &Rc<Self>) {
        if let Some(watch) = self.watch.borrow_mut().take() {
            // SAFETY: 这是 `addGlobalMonitor…` 刚才给的那个对象，只摘一次。
            unsafe { NSEvent::removeMonitor(&watch) };
        }
        if self.shown.replace(false) {
            self.fade(0.0);
        }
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

/// 画菜单栏图标：一个圆角框里一个字，只用 `ink` 一种颜色；`attention` 时右上角多一个实心圆点。
fn badge_in(letter: &str, attention: bool, ink: Retained<NSColor>) -> Retained<NSImage> {
    let letter = letter.to_owned();
    let block = RcBlock::new(move |area: NSRect| -> Bool {
        // 图可能被放大着画（探测用），所以尺寸都按这张图现在的大小算。
        let unit = area.size.width / BADGE;
        let inset = (BADGE - DISC) / 2.0 * unit;
        theme::glyph(
            rect(
                area.origin.x + unit,
                area.origin.y + inset,
                area.size.width - 2.0 * unit,
                DISC * unit,
            ),
            &letter,
            &ink,
        );
        if attention {
            let dot = DOT * unit;
            ink.setFill();
            NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(
                    area.origin.x + area.size.width - dot,
                    area.origin.y + area.size.height - dot,
                ),
                NSSize::new(dot, dot),
            ))
            .fill();
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(BADGE, BADGE), false, &block)
}

/// Claude 自己带的菜单栏图标在它的程序包里叫什么。是一张模板图（只有形状，颜色由系统定）。
const LOGO: &str = "Contents/Resources/TrayIconTemplate.png";

/// 从一份 Claude 程序包里读它自带的菜单栏图标。读不到（以后的版本改了名字、挪了地方）就没有。
fn logo(copy: &Path) -> Option<Retained<NSImage>> {
    let file = copy.join(LOGO);
    let image =
        NSImage::initWithContentsOfFile(NSImage::alloc(), &NSString::from_str(file.to_str()?))?;
    let size = image.size();
    (image.isValid() && size.width > 0.0 && size.height > 0.0).then_some(image)
}

/// 真正放到菜单栏上的图标：一张模板图，颜色由系统按菜单栏的深浅来定，和原生图标一样。
/// 有 Claude 自带的标志就用它，`attention` 时右上角多一个实心圆点；没有就画一个框里写着首字的。
fn badge(logo: Option<&Retained<NSImage>>, letter: &str, attention: bool) -> Retained<NSImage> {
    let image = match logo {
        Some(logo) => {
            let logo = logo.clone();
            let size = logo.size();
            let block = RcBlock::new(move |area: NSRect| -> Bool {
                logo.drawInRect(area);
                if attention {
                    let dot = DOT * area.size.width / size.width;
                    NSColor::blackColor().setFill();
                    NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                        NSPoint::new(
                            area.origin.x + area.size.width - dot - 1.0,
                            area.origin.y + area.size.height - dot - 2.0,
                        ),
                        NSSize::new(dot, dot),
                    ))
                    .fill();
                }
                Bool::YES
            });
            NSImage::imageWithSize_flipped_drawingHandler(size, false, &block)
        }
        None => badge_in(letter, attention, NSColor::blackColor()),
    };
    image.setTemplate(true);
    image
}

/// 把一排徽标放大画在一张图上，上半张垫浅色菜单栏的底、下半张垫深色的，每个徽标再画一个带红点的。
/// 探测用：不需要屏幕亮着就能看徽标在两种菜单栏上长什么样。返回 TIFF 数据。
pub fn sample_sheet(
    samples: &[(String, Color)],
    scale: f64,
    copy: Option<&Path>,
) -> Option<Retained<objc2_foundation::NSData>> {
    let cell = (BADGE + 8.0) * scale;
    let width = cell * (samples.len() as f64) * 2.0;
    let samples = samples.to_vec();
    // 给了一份 Claude 程序包的话，浅色那一排的头一个换成它自带的标志（模板图是黑的，只在浅底上看得见）。
    let logo = copy.and_then(logo);
    let block = RcBlock::new(move |area: NSRect| -> Bool {
        for (row, shade) in [(0.0, 0.16), (1.0, 0.93)] {
            NSColor::colorWithSRGBRed_green_blue_alpha(shade, shade, shade, 1.0).setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(area.origin.x, area.origin.y + row * cell),
                NSSize::new(area.size.width, cell),
            ));
            for (index, (letter, _)) in samples.iter().enumerate() {
                for (slot, attention) in [(0.0, false), (1.0, true)] {
                    let at = NSPoint::new(
                        area.origin.x + ((index as f64) * 2.0 + slot) * cell + 4.0 * scale,
                        area.origin.y + row * cell + 4.0 * scale,
                    );
                    // 系统给模板图上的颜色：深色菜单栏上是白，浅色上是黑。
                    let ink = if row == 0.0 {
                        NSColor::whiteColor()
                    } else {
                        NSColor::blackColor()
                    };
                    let area = NSRect::new(at, NSSize::new(BADGE * scale, BADGE * scale));
                    match &logo {
                        Some(logo) if index == 0 && row == 1.0 => {
                            badge(Some(logo), letter, attention).drawInRect(area);
                        }
                        _ => badge_in(letter, attention, ink).drawInRect(area),
                    }
                }
            }
        }
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(width, cell * 2.0), false, &block)
        .TIFFRepresentation()
}

/// 探测用：一块不摆出来的面板，里面是做样子的内容。
fn sample_panel(mtm: MainThreadMarker) -> Rc<Panel> {
    let panel = Panel::new(mtm);
    let content = Content {
        title: "work · Claude 18.19841.1".to_owned(),
        notices: vec![Notice::new(
            "Claude 18.20000.0 is installed; reopen this profile to use it (running 18.19841.1)",
        )],
        border: true,
        label: false,
        borders_allowed: true,
        shortcut: "⌃⌥1".to_owned(),
        accounts: vec![
            Account {
                name: "work".to_owned(),
                color: crate::look::PALETTE[1].1,
                running: true,
                used: "5h 39% · 7d 92%".to_owned(),
                detail: "full ~1 d 4 h early · 40 min ago".to_owned(),
                early: true,
                best: false,
            },
            Account {
                name: "personal".to_owned(),
                color: crate::look::PALETTE[4].1,
                running: false,
                used: "5h 0% · 7d 31%".to_owned(),
                detail: "resets in 4 d 2 h · 3 h ago".to_owned(),
                early: false,
                best: true,
            },
        ],
    };
    let height = panel_height(content.notices.len(), content.accounts.len());
    panel
        .window
        .setFrame_display(rect(0.0, 0.0, PANEL_WIDTH, height), false);
    let face = &panel.face;
    face.ivars().color.set(crate::look::PALETTE[1].1);
    *face.ivars().content.borrow_mut() = Some(content);
    face.sync();
    panel
}

/// 不弹出来，列出面板交给辅助功能的东西（读屏的人听得到什么、各在哪）。探测用。
pub fn spoken_tree(mtm: MainThreadMarker) -> Vec<String> {
    super::ax::tree(&sample_panel(mtm).window)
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
    let panel = sample_panel(mtm);
    let face = &panel.face;
    if let Some(row) = face.ivars().rows.borrow().first() {
        row.light();
    }
    // SAFETY: AppKit 导出的两个常量，进程存续期间一直有效。
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name).ok_or("no such appearance")?;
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
    /// Claude 自带的菜单栏标志，读得到的话。
    logo: Option<Retained<NSImage>>,
    /// 图标现在画没画“有事要看”的点。没变就不重画。
    drawn: Cell<Option<bool>>,
}

impl Status {
    /// 在菜单栏放一项。左键点它调 `clicked`（去管理窗口）；它说没处理（返回假），或者是右键、按着 Control 点的，
    /// 就弹出面板。`opening` 在面板每次要打开之前被调一次，`chosen` 在点了面板里某一项之后被调。
    ///
    /// `key` 用来让系统分开记每个 profile 的这一项被拖到了菜单栏的哪里。
    pub fn new(
        mtm: MainThreadMarker,
        letter: String,
        copy: Option<&Path>,
        key: &str,
        clicked: impl Fn() -> bool + 'static,
        opening: impl Fn() + 'static,
        chosen: impl Fn(Choice) + 'static,
    ) -> Self {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setAutosaveName(Some(&NSString::from_str(key)));
        let panel = Panel::new(mtm);
        // 点了一项：先收面板，再告诉叠加层。
        let closing = Rc::downgrade(&panel);
        *panel.face.ivars().picked.borrow_mut() = Some(Box::new(move |choice| {
            if let Some(panel) = closing.upgrade() {
                panel.close();
            }
            chosen(choice);
        }));
        let escaping = Rc::downgrade(&panel);
        *panel.face.ivars().dismiss.borrow_mut() = Some(Box::new(move || {
            if let Some(panel) = escaping.upgrade() {
                panel.close();
            }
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
                // 右键，或者按着 Control 的左键：要的是面板。
                let secondary = NSApplication::sharedApplication(mtm)
                    .currentEvent()
                    .is_some_and(|event| {
                        event.r#type() == NSEventType::RightMouseUp
                            || event
                                .modifierFlags()
                                .contains(NSEventModifierFlags::Control)
                    });
                if !secondary {
                    // 普通的左键：面板开着就先收掉，然后去管理窗口。
                    if panel.is_open() {
                        panel.close();
                    }
                    if clicked() {
                        return;
                    }
                }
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
            // 左键、右键松开都算点了它。
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
            button.setToolTip(Some(&NSString::from_str(
                "Click to open Claude Profiles. Right-click for this profile's quick settings.",
            )));
        }
        Self {
            mtm,
            item,
            panel,
            _handler: handler,
            letter,
            logo: copy.and_then(logo),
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

    /// 面板里用什么颜色、菜单栏图标要不要“有事要看”的点。图标本身不上色，跟系统的菜单栏走。
    pub fn badge(&self, color: Color, attention: bool) {
        self.panel.face.ivars().color.set(color);
        self.panel.face.sync();
        if self.drawn.replace(Some(attention)) == Some(attention) {
            return;
        }
        if let Some(button) = self.item.button(self.mtm) {
            button.setImage(Some(&badge(self.logo.as_ref(), &self.letter, attention)));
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
        let resized = face.shape() != (content.notices.len(), content.accounts.len());
        *face.ivars().content.borrow_mut() = Some(content.clone());
        face.sync();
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
    fn the_rows_move_down_when_there_are_notices() {
        assert_eq!(row_rect(0, 0, 1).origin.y - row_rect(0, 0, 0).origin.y, ROW);
        assert!(row_rect(2, 0, 0).origin.y > row_rect(0, 0, 0).origin.y);
        assert!(panel_height(2, 0) > panel_height(0, 0));
        // 最后一行整个在面板里面。
        let last = row_rect(0, 0, ROWS.len() - 1);
        assert!(last.origin.y + last.size.height < panel_height(0, 0));
        // 第二组和第一组之间多隔一段。
        let before = row_rect(0, 0, SECOND_GROUP - 1);
        assert!(row_rect(0, 0, SECOND_GROUP).origin.y - before.origin.y > ROW);
    }

    #[test]
    fn the_arrow_keys_walk_the_rows_and_wrap() {
        let all = [true; ROWS.len()];
        let last = ROWS.len() - 1;
        assert_eq!(next_row(None, 1, &all), Some(0));
        assert_eq!(next_row(None, -1, &all), Some(last));
        assert_eq!(next_row(Some(0), 1, &all), Some(1));
        assert_eq!(next_row(Some(last), 1, &all), Some(0));
        assert_eq!(next_row(Some(0), -1, &all), Some(last));
        // 边框被停用的时候那两个开关点不了：上下键跳过它们。
        let no_borders = [true, false, false, true, true];
        assert_eq!(next_row(Some(0), 1, &no_borders), Some(3));
        assert_eq!(next_row(Some(3), -1, &no_borders), Some(0));
        assert_eq!(next_row(None, 1, &[false; ROWS.len()]), None);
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
