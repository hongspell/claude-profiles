//! 自己画的按钮：胶囊形的按钮、开关、列表里的一行、一个色块、面板里的一行。
//! 不带颜色、不发光：主要的那个是一块白（浅色外观里是一块黑），别的是一层淡淡的灰；
//! 控件一律是两头全圆的胶囊，色块和头像是正圆。
//!
//! 它们都还是真的 NSButton（只是不让系统画）：点击、空格键、Tab 键走到它、目标和动作、
//! 辅助功能里的身份（按钮、勾选框、单选项）都是系统原来那一套，这里只换了长相。
//! 视图比看得见的形状四周各大一圈（焦点环画在外面）；只有形状以内才收得到鼠标。
//!
//! 点一下会有一个很短的回应，过后完全静止：按下去缩到 0.97，松开回来；主要按钮的箭头飞出去再从左边回来；
//! 开关的钮被拉长着滑过去；色块的圈扩出来；面板里的行闪一下再办事。
//! 系统开了“减弱动态效果”时这些都没有。

use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
};
use objc2_app_kit::{
    NSAccessibilityButtonRole, NSAccessibilityCheckBoxRole, NSAccessibilityRadioButtonRole,
    NSApplication, NSBezierPath, NSButton, NSButtonType, NSControl, NSControlStateValueOff,
    NSControlStateValueOn, NSEvent, NSGradient, NSHapticFeedbackManager, NSHapticFeedbackPattern,
    NSHapticFeedbackPerformanceTime, NSHapticFeedbackPerformer, NSResponder, NSTrackingArea,
    NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSArray, NSNumber, NSPoint, NSRect, NSString};

use super::theme::{self, Access, Pulse, Theme, Tween, Weight};
use crate::look::Color;

/// 形状四周留给光晕的地方。
pub const MARGIN: f64 = 12.0;
const TRACK_WIDTH: f64 = 30.0;
const TRACK_HEIGHT: f64 = 18.0;
/// 光亮起来、开关滑过去各用多久。
const HOVER_SECS: f64 = theme::QUICK;
const SLIDE_SECS: f64 = theme::FAST;
/// 按下去缩小、点完之后那一下回应各用多久。
const PRESS_SECS: f64 = 0.12;
const PULSE_SECS: f64 = theme::MEDIUM;
/// 按到底小多少；色块按到底小多少。
const SINK: f64 = 1.0 - theme::PRESSED;
const SWATCH_SINK: f64 = 0.10;
/// 面板里的行闪多久再办事。
const BLINK_SECS: f64 = 0.11;
/// 过渡的时候多久画一帧。
const FRAME_SECS: f64 = 1.0 / 60.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 主要的那个：实心渐变，一直发光。
    Primary,
    /// 不强调的：平时只有一道细边，鼠标停上去才发光。
    Quiet,
    /// 危险的（删除）：同上，光和字是红的。
    Danger,
    /// 开关：左边一个轨道，右边是字。
    Switch,
    /// 列表里的一行：圆点、名字，在运行的话右边一个绿点。选中的那一行“开着”。
    Row,
    /// 一个色块。现在用的那个“开着”，外面套一个圈。
    Swatch,
    /// 弹出面板里的一行：字在左边，可以在右边带一个开关。键盘或鼠标走到它，它就亮。
    MenuRow,
    /// 一个文字链接：带下划线的小字，没有底也没有边。给一行里顺手的小操作用。
    Link,
    /// 只有字、颜色很淡的按钮，鼠标停上去变红。给“删除”用：要有，但不该显眼。
    Plain,
    /// 侧栏里“新建”的那一行：一个圈着的加号，后面是字。
    Add,
}

impl Kind {
    /// 这种按钮的视图比看得见的形状大多少。列表里的行挨得紧，不往外发光。
    fn margin(self) -> f64 {
        match self {
            Self::Row | Self::Add => 0.0,
            _ => MARGIN,
        }
    }
}

pub struct Ivars {
    kind: Kind,
    tint: Cell<Color>,
    /// 光有多亮，0 到 1。
    hover: Tween,
    /// 开关的钮滑到哪了，0 到 1。
    slide: Tween,
    /// 按下去多少了，0 到 1。
    press: Tween,
    /// 点完之后的那一下回应。
    pulse: Pulse,
    /// 点在哪了（横坐标，自己的坐标里）：光从这里扫开。
    at: Cell<f64>,
    /// 鼠标指针在哪（自己的坐标里）。还没进来过就是没有。
    pointer: Cell<Option<NSPoint>>,
    /// 探测用：姿势是摆好的，画的时候不要再跟着真实状态走。
    posed: Cell<bool>,
    /// 开关的位置定过没有。第一次画直接到位，不滑。
    placed: Cell<bool>,
    /// 是不是正在一帧一帧地画过渡。
    ticking: Cell<bool>,
    /// 列表行：在运行。
    live: Cell<bool>,
    /// 面板行：右边带不带开关。
    toggle: Cell<bool>,
    /// 面板行：字是红的（“退出”）。
    grave: Cell<bool>,
    /// 菜单行右边的一行小字（那一行的快捷键）；列表行右边的小字（这个账号用了百分之几）。
    hint: RefCell<String>,
    /// 列表行：右边的小字写得醒目一点（余量最多的那个账号）。
    strong: Cell<bool>,
    /// 面板行：这一行是一个账号——左边画头像，名字下面多一行小字（[`GlowButton::set_detail`]）。
    face: Cell<bool>,
    detail: RefCell<String>,
    /// 读屏念的话。没设就念标题。
    spoken: RefCell<Option<String>>,
}

define_class!(
    // SAFETY: NSButton 可以被子类化；这个类只换了画法、多收了鼠标进出和焦点变化，不实现 `Drop`。
    #[unsafe(super(NSButton, NSControl, NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    pub struct GlowButton;

    impl GlowButton {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        // 要系统每次都来叫 `drawRect:`，不走“直接改图层”的那条路。
        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            false
        }

        // 只有看得见的形状以内才算点着了：四周留给光晕的那一圈会和旁边的按钮叠在一起。
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> Option<&NSView> {
            if self.isHidden() {
                return None;
            }
            // SAFETY: 只是读一下父视图，用完就放。
            let parent = unsafe { self.superview() };
            let at = self.convertPoint_fromView(point, parent.as_deref());
            let view: &NSView = self;
            inside(self.reach(), at).then_some(view)
        }

        // 点着了（鼠标、空格键、读屏的“按下”都走这里）：先给一下回应，再把动作发出去。
        #[unsafe(method(sendAction:to:))]
        fn send_action(&self, action: Option<Sel>, target: Option<&AnyObject>) -> bool {
            self.fire(action, target)
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            if self.ivars().kind == Kind::MenuRow {
                // 面板里和系统菜单一样：鼠标到哪，哪一行就是当前行，键盘接着从这里走。
                if self.isEnabled()
                    && let Some(window) = self.window()
                {
                    window.makeFirstResponder(Some(self));
                }
                return;
            }
            self.point(event);
            self.glow(1.0);
        }

        // 指针在按钮上挪：边上的光跟着走。
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            self.point(event);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            if self.ivars().kind == Kind::MenuRow {
                if self.focused()
                    && let Some(window) = self.window()
                {
                    // SAFETY: 只是读一下父视图，用完就放。
                    let parent = unsafe { self.superview() };
                    let parent: Option<&NSResponder> = parent.as_deref().map(|view| &**view);
                    window.makeFirstResponder(parent);
                }
                return;
            }
            self.glow(0.0);
        }

        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            // SAFETY: 转给父类的同名方法，没有参数，返回 BOOL。
            let accepted: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if accepted && self.ivars().kind == Kind::MenuRow {
                self.glow(1.0);
            }
            accepted
        }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            // SAFETY: 转给父类的同名方法，没有参数，返回 BOOL。
            let released: bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if released && self.ivars().kind == Kind::MenuRow {
                self.glow(0.0);
            }
            released
        }

        // 键盘焦点环照着看得见的形状画，不照着整个视图。面板里的行不要环：亮着的那一行就是焦点。
        #[unsafe(method(drawFocusRingMask))]
        fn draw_focus_ring_mask(&self) {
            if self.ivars().kind != Kind::MenuRow {
                self.outline().fill();
            }
        }

        #[unsafe(method(focusRingMaskBounds))]
        fn focus_ring_mask_bounds(&self) -> NSRect {
            if self.ivars().kind == Kind::MenuRow {
                NSRect::ZERO
            } else {
                self.shape()
            }
        }

        // 下面这些是读屏来问的。系统的按钮平时让里面的 cell 去答，而 cell 只认得系统自己画的那几种长相；
        // 所以这里说“我自己就是那个元素，里面没有别的”，然后自己答。

        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            true
        }

        #[unsafe(method_id(accessibilityChildren))]
        fn accessibility_children(&self) -> Option<Retained<NSArray>> {
            None
        }

        #[unsafe(method(isAccessibilityEnabled))]
        fn is_accessibility_enabled(&self) -> bool {
            self.isEnabled()
        }

        // 读屏的“按下”：和点它一样。
        #[unsafe(method(accessibilityPerformPress))]
        fn accessibility_perform_press(&self) -> bool {
            let enabled = self.isEnabled();
            if enabled {
                // SAFETY: 在主线程上（这个类只在主线程上用），发送者传空是允许的。
                unsafe { self.performClick(None) };
            }
            enabled
        }

        // 是什么：开关（和带开关的面板行）是勾选框，列表行和色块是一组里选一个，其余是按钮。
        #[unsafe(method_id(accessibilityRole))]
        fn accessibility_role(&self) -> Option<Retained<NSString>> {
            // SAFETY: 这三个都是 AppKit 导出的常量字符串，进程存续期间一直有效。
            let role = unsafe {
                match self.ivars().kind {
                    Kind::Switch => NSAccessibilityCheckBoxRole,
                    Kind::MenuRow if self.ivars().toggle.get() => NSAccessibilityCheckBoxRole,
                    Kind::Row | Kind::Swatch => NSAccessibilityRadioButtonRole,
                    _ => NSAccessibilityButtonRole,
                }
            };
            Some(role.retain())
        }

        // 叫什么。
        #[unsafe(method_id(accessibilityLabel))]
        fn accessibility_label(&self) -> Option<Retained<NSString>> {
            let spoken = self.ivars().spoken.borrow();
            Some(match spoken.as_deref() {
                Some(text) => NSString::from_str(text),
                None => self.title(),
            })
        }

        // 开着没有、选中没有：1 或 0。普通按钮没有这一项。
        #[unsafe(method_id(accessibilityValue))]
        fn accessibility_value(&self) -> Option<Retained<NSNumber>> {
            let stateful = match self.ivars().kind {
                Kind::Switch | Kind::Row | Kind::Swatch => true,
                Kind::MenuRow => self.ivars().toggle.get(),
                _ => false,
            };
            stateful.then(|| NSNumber::new_bool(self.state() == NSControlStateValueOn))
        }

        // 在哪：看得见的那个形状，不算四周留给光晕的那一圈。屏幕坐标。
        #[unsafe(method(accessibilityFrame))]
        fn accessibility_frame(&self) -> NSRect {
            let in_window = self.convertRect_toView(self.shape(), None);
            match self.window() {
                Some(window) => window.convertRectToScreen(in_window),
                None => in_window,
            }
        }
    }
);

fn inside(area: NSRect, at: NSPoint) -> bool {
    at.x >= area.origin.x
        && at.x < area.origin.x + area.size.width
        && at.y >= area.origin.y
        && at.y < area.origin.y + area.size.height
}

impl GlowButton {
    /// `frame` 是看得见的那个形状（开关的话是轨道加字）的位置；视图自己会往外多占一圈。
    pub fn new(
        mtm: MainThreadMarker,
        title: &str,
        kind: Kind,
        frame: NSRect,
        target: &AnyObject,
        action: Sel,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            kind,
            tint: Cell::new(theme::ACCENT),
            hover: Tween::new(0.0, HOVER_SECS),
            slide: Tween::new(0.0, SLIDE_SECS),
            press: Tween::new(0.0, PRESS_SECS),
            pulse: Pulse::new(PULSE_SECS),
            at: Cell::new(0.0),
            posed: Cell::new(false),
            pointer: Cell::new(None),
            placed: Cell::new(false),
            ticking: Cell::new(false),
            live: Cell::new(false),
            toggle: Cell::new(false),
            grave: Cell::new(false),
            hint: RefCell::new(String::new()),
            strong: Cell::new(false),
            face: Cell::new(false),
            detail: RefCell::new(String::new()),
            spoken: RefCell::new(None),
        });
        let outer = theme::inset(frame, -kind.margin());
        // SAFETY: `initWithFrame:` 是 NSButton（继承自 NSView）的指定初始化方法，参数是一个 NSRect。
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: outer] };
        this.setTitle(&NSString::from_str(title));
        this.setBordered(false);
        if kind == Kind::Switch {
            this.setButtonType(NSButtonType::Toggle);
        }
        // SAFETY: 目标对象由调用方留着，和按钮活得一样久；它实现了这个选择器，参数是一个对象。
        unsafe {
            this.setTarget(Some(target));
            this.setAction(Some(action));
        }
        this.track();
        this
    }

    /// 只在看得见的形状以内才算鼠标进来了。大小变了（换了标题的胶囊按钮）要重新划一次。
    fn track(&self) {
        for area in self.trackingAreas().iter() {
            self.removeTrackingArea(&area);
        }
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveAlways;
        let owner: &AnyObject = self;
        // SAFETY: 所有者是这个视图自己，它实现了鼠标进出的两个方法；跟踪区域由视图留着。
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                self.reach(),
                options,
                Some(owner),
                None,
            )
        };
        self.addTrackingArea(&area);
    }

    /// 把看得见的形状挪到 `frame`，大小也跟着（标题换了、字宽变了的文字链接要用）。
    pub fn place(&self, frame: NSRect) {
        let outer = theme::inset(frame, -self.ivars().kind.margin());
        let before = self.frame();
        if before != outer {
            self.setFrame(outer);
            if before.size != outer.size {
                self.track();
            }
        }
    }

    /// 发什么颜色的光。主要按钮和开关跟着选中的 profile 的颜色走。
    pub fn set_tint(&self, tint: Color) {
        if self.ivars().tint.replace(tint) != tint {
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 开着还是关着（开关），选中没选中（列表行、色块）。读屏听到的也是这个。
    pub fn set_on(&self, on: bool) {
        let state = if on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        };
        if self.state() != state {
            self.setState(state);
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 标题变了才换，免得白白重画。
    pub fn set_name(&self, title: &str) {
        if self.title().to_string() != title {
            self.setTitle(&NSString::from_str(title));
        }
    }

    /// 列表行：在不在运行。
    pub fn set_live(&self, live: bool) {
        if self.ivars().live.replace(live) != live {
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 面板行：右边带不带开关。
    /// 面板行：字用红的。
    pub fn set_grave(&self, grave: bool) {
        if self.ivars().grave.replace(grave) != grave {
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 面板行当“一个账号”用：左边画头像，在运行的话名字后面一个绿点。
    pub fn set_face(&self, face: bool) {
        if self.ivars().face.replace(face) != face {
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 账号行名字下面的一行小字。
    pub fn set_detail(&self, detail: &str) {
        if *self.ivars().detail.borrow() != detail {
            detail.clone_into(&mut self.ivars().detail.borrow_mut());
            NSView::setNeedsDisplay(self, true);
        }
    }

    pub fn set_strong(&self, strong: bool) {
        if self.ivars().strong.replace(strong) != strong {
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 菜单行、列表行右边写一行小字（空的就是不写）。
    pub fn set_hint(&self, hint: &str) {
        if *self.ivars().hint.borrow() != hint {
            hint.clone_into(&mut self.ivars().hint.borrow_mut());
            NSView::setNeedsDisplay(self, true);
        }
    }

    pub fn set_toggle(&self, toggle: bool) {
        if self.ivars().toggle.replace(toggle) != toggle {
            NSView::setNeedsDisplay(self, true);
        }
    }

    /// 读屏念的话（不设就念标题）。
    pub fn describe(&self, text: &str) {
        if self.ivars().spoken.borrow().as_deref() != Some(text) {
            *self.ivars().spoken.borrow_mut() = Some(text.to_owned());
        }
    }

    /// 探测用：直接画成亮着的样子。
    pub fn light(&self) {
        self.ivars().hover.snap(1.0);
        NSView::setNeedsDisplay(self, true);
    }

    /// 探测用：摆成点击过程中某一刻的样子。`press` 是按下去多少，`pulse` 是点完之后的回应走到哪，
    /// `slide` 是开关（或色块的圈）走到哪，`at` 是点在形状里多靠右（0 到 1）。
    pub fn pose(&self, hover: f64, press: f64, pulse: Option<f64>, slide: Option<f64>, at: f64) {
        let ivars = self.ivars();
        ivars.posed.set(true);
        ivars.hover.snap(hover);
        ivars.press.snap(press);
        ivars.pulse.pin(pulse);
        if let Some(slide) = slide {
            ivars.placed.set(true);
            ivars.slide.snap(slide);
        }
        let shape = self.shape();
        let x = shape.origin.x + shape.size.width * at;
        ivars.at.set(x);
        ivars
            .pointer
            .set((hover > 0.0).then(|| NSPoint::new(x, shape.origin.y + shape.size.height * 0.3)));
        NSView::setNeedsDisplay(self, true);
    }

    /// 记下指针在哪。只有按钮（不是开关、行、色块）用得着。
    fn point(&self, event: &NSEvent) {
        if !matches!(
            self.ivars().kind,
            Kind::Primary | Kind::Quiet | Kind::Danger
        ) {
            return;
        }
        let at = self.convertPoint_fromView(event.locationInWindow(), None);
        self.ivars().pointer.set(Some(at));
        NSView::setNeedsDisplay(self, true);
    }

    /// 点着了：给一下回应，再把动作发给目标。返回动作有没有人接。
    fn fire(&self, action: Option<Sel>, target: Option<&AnyObject>) -> bool {
        let ivars = self.ivars();
        let stateful = match ivars.kind {
            Kind::Switch | Kind::Swatch => true,
            Kind::MenuRow => ivars.toggle.get(),
            _ => false,
        };
        if stateful {
            // 触控板上轻轻“嗒”一下。没有这种触控板的机器上什么都不会发生。
            NSHapticFeedbackManager::defaultPerformer().performFeedbackPattern_performanceTime(
                NSHapticFeedbackPattern::LevelChange,
                NSHapticFeedbackPerformanceTime::Now,
            );
        }
        let app = NSApplication::sharedApplication(self.mtm());
        let Some(action) = action else {
            return false;
        };
        if Access::now().still {
            // SAFETY: 目标和动作是调用方（按钮自己）给的那一对，发送者是这个按钮。
            return unsafe { app.sendAction_to_from(action, target, Some(self)) };
        }
        let shape = self.shape();
        let mut x = shape.origin.x + shape.size.width / 2.0;
        if let Some(window) = self.window() {
            let here = self.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
            if inside(shape, here) {
                x = here.x;
            }
        }
        ivars.at.set(x);
        ivars.pulse.start();
        self.animate();
        if ivars.kind == Kind::MenuRow && !ivars.toggle.get() {
            // 和系统菜单一样：先闪一下，再办事（办的事多半会把面板关掉，不等就看不见这一下）。
            let me = self.retain();
            let target = target.map(|target| target.retain());
            let _ = super::after(BLINK_SECS, move || {
                let app = NSApplication::sharedApplication(me.mtm());
                // SAFETY: 同上；目标在这段时间里由这里留着。
                let _ = unsafe { app.sendAction_to_from(action, target.as_deref(), Some(&*me)) };
            });
            return true;
        }
        // SAFETY: 同上。
        unsafe { app.sendAction_to_from(action, target, Some(self)) }
    }

    /// 键盘焦点是不是在它身上。
    pub fn focused(&self) -> bool {
        let me: &NSResponder = self;
        self.window()
            .and_then(|window| window.firstResponder())
            .is_some_and(|first| std::ptr::eq(&*first, me))
    }

    /// 看得见的形状，在自己的坐标里。
    fn shape(&self) -> NSRect {
        theme::inset(self.bounds(), self.ivars().kind.margin())
    }

    /// 鼠标点得着、停得住的范围。色块比画出来的大一圈，好点。
    fn reach(&self) -> NSRect {
        match self.ivars().kind {
            Kind::Swatch => theme::inset(self.shape(), -4.0),
            _ => self.shape(),
        }
    }

    /// 形状的轮廓：焦点环照着它画。
    fn outline(&self) -> Retained<NSBezierPath> {
        let shape = self.shape();
        let rounded = |area: NSRect, radius: f64| {
            NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(area, radius, radius)
        };
        let half = shape.size.height / 2.0;
        match self.ivars().kind {
            Kind::Swatch => NSBezierPath::bezierPathWithOvalInRect(theme::inset(shape, -4.0)),
            Kind::MenuRow => rounded(shape, half.min(15.0)),
            Kind::Switch => rounded(theme::inset(shape, -2.0), half + 2.0),
            _ => rounded(shape, half),
        }
    }

    /// 光往亮（1）或者往暗（0）走。
    fn glow(&self, to: f64) {
        if self.ivars().hover.aim(to, Access::now().still) {
            self.animate();
        }
    }

    /// 有东西在过渡：一帧一帧地画，到位了就停。
    fn animate(&self) {
        NSView::setNeedsDisplay(self, true);
        if self.ivars().ticking.replace(true) {
            return;
        }
        self.tick();
    }

    fn tick(&self) {
        let ivars = self.ivars();
        NSView::setNeedsDisplay(self, true);
        let moving = ivars.hover.moving()
            || ivars.slide.moving()
            || ivars.press.moving()
            || ivars.pulse.active();
        if !moving {
            ivars.ticking.set(false);
            return;
        }
        let me = self.retain();
        let _ = super::after(FRAME_SECS, move || me.tick());
    }

    fn draw(&self) {
        let ivars = self.ivars();
        let theme = Theme::of(self);
        let shape = self.shape();
        let enabled = self.isEnabled();
        let on = self.state() == NSControlStateValueOn;
        let level = if enabled { ivars.hover.value() } else { 0.0 };
        let title = self.title().to_string();
        let dim = if enabled { 1.0 } else { 0.4 };
        // 开关的位置：第一次画直接到位，之后变了就滑过去。
        let still = Access::now().still;
        let wanted = if on { 1.0 } else { 0.0 };
        if ivars.posed.get() {
            // 姿势是摆好的。
        } else if !ivars.placed.replace(true) {
            ivars.slide.snap(wanted);
        } else if ivars.slide.aim(wanted, still) {
            self.animate();
        }
        let slid = ivars.slide.value();
        // 按着的时候往下沉，松开回来。
        let held = if enabled && self.isHighlighted() {
            1.0
        } else {
            0.0
        };
        if !ivars.posed.get() && ivars.press.aim(held, still) {
            self.animate();
        }
        let press = ivars.press.value();
        // 点完之后的那一下：`pulse` 从 0 走到 1。松开后略微弹过头再回位。
        let pulse = ivars.pulse.progress();
        let scale = match ivars.kind {
            Kind::Swatch => 1.0 - SWATCH_SINK * press,
            Kind::Switch | Kind::MenuRow => 1.0,
            Kind::Row | Kind::Add => 1.0 - SINK * 0.6 * press,
            _ => 1.0 - SINK * press,
        };
        let centered = |ink: &objc2_app_kit::NSColor, size: f64| {
            theme::write_centered(
                &title,
                shape,
                &theme::font(size, Weight::Medium, false),
                ink,
            );
        };

        theme::scaled(shape, scale, || match ivars.kind {
            Kind::Switch => {
                let track = theme::rect(
                    shape.origin.x,
                    shape.origin.y + (shape.size.height - TRACK_HEIGHT) / 2.0,
                    TRACK_WIDTH,
                    TRACK_HEIGHT,
                );
                theme::switch(track, slid, &theme, enabled);
                let font = theme::font(13.0, Weight::Regular, false);
                let size = theme::measure(&title, &font);
                let ink = if on || level > 0.5 {
                    theme.text()
                } else {
                    theme.secondary()
                };
                theme::write(
                    &title,
                    track.origin.x + TRACK_WIDTH + 8.0,
                    shape.origin.y + (shape.size.height - size.height) / 2.0,
                    &font,
                    &ink.colorWithAlphaComponent(dim),
                );
            }
            Kind::Row => self.draw_row(&theme, shape, on, level, &title),
            Kind::Add => {
                if level > 0.0 {
                    theme.hover(level).setFill();
                    self.outline().fill();
                }
                let ink = if level > 0.5 {
                    theme.text()
                } else {
                    theme.tertiary()
                };
                let (cx, cy) = (
                    shape.origin.x + 19.0,
                    shape.origin.y + shape.size.height / 2.0,
                );
                let circle = NSBezierPath::bezierPathWithOvalInRect(theme::rect(
                    cx - 10.5,
                    cy - 10.5,
                    21.0,
                    21.0,
                ));
                circle.setLineWidth(1.0);
                theme.edge().setStroke();
                circle.stroke();
                ink.setFill();
                NSBezierPath::fillRect(theme::rect(cx - 4.0, cy - 0.6, 8.0, 1.2));
                NSBezierPath::fillRect(theme::rect(cx - 0.6, cy - 4.0, 1.2, 8.0));
                let font = theme::font(13.0, Weight::Medium, false);
                let size = theme::measure(&title, &font);
                theme::write(
                    &title,
                    shape.origin.x + 40.0,
                    cy - size.height / 2.0,
                    &font,
                    &ink,
                );
            }
            Kind::Link => {
                // 一颗小灰胶囊。
                theme.control().setFill();
                self.outline().fill();
                if level > 0.0 {
                    theme.hover(level).setFill();
                    self.outline().fill();
                }
                let ink = if level > 0.5 {
                    theme.text()
                } else {
                    theme.secondary()
                };
                centered(&ink.colorWithAlphaComponent(dim), 12.0);
            }
            Kind::Plain => {
                let ink = if level > 0.5 {
                    theme::solid(theme::DANGER, 0.14 * level).setFill();
                    self.outline().fill();
                    theme.tone(theme::DANGER)
                } else {
                    theme.tertiary()
                };
                centered(&ink.colorWithAlphaComponent(dim), 12.0);
            }
            Kind::Swatch => {
                let tint = ivars.tint.get();
                theme::solid(tint, 1.0).setFill();
                NSBezierPath::bezierPathWithOvalInRect(shape).fill();
                // 现在用的那个外面套一个圈：选中时从色块边上扩出来（略微冲过头再收回），换走时收回去。
                // 鼠标停着的那个，圈淡淡地亮起来。
                let ring = slid.max(0.35 * level);
                if ring > 0.0 {
                    let out =
                        3.25 * theme::overshoot(slid).max(if level > 0.0 { 1.0 } else { 0.0 });
                    let path = NSBezierPath::bezierPathWithOvalInRect(theme::inset(shape, -out));
                    path.setLineWidth(1.5);
                    theme.text().colorWithAlphaComponent(ring).setStroke();
                    path.stroke();
                }
            }
            Kind::MenuRow => {
                // 当前行垫一层不带颜色的底；点着了先暗一下再亮回来。
                let blink = pulse.map_or(1.0, |at| {
                    1.0 - 0.8 * (std::f64::consts::PI * (at * 2.2).min(1.0)).sin()
                });
                if level > 0.0 {
                    theme
                        .selected()
                        .colorWithAlphaComponent(theme.selected().alphaComponent() * level * blink)
                        .setFill();
                    self.outline().fill();
                }
                if ivars.face.get() {
                    self.draw_account(&theme, shape, &title);
                    return;
                }
                let ink = if !enabled {
                    theme.tertiary()
                } else if ivars.grave.get() {
                    theme.tone(theme::DANGER)
                } else {
                    theme.text()
                };
                let font = theme::font(13.0, Weight::Regular, false);
                let size = theme::measure(&title, &font);
                theme::write(
                    &title,
                    shape.origin.x + 12.0,
                    shape.origin.y + (shape.size.height - size.height) / 2.0,
                    &font,
                    &ink,
                );
                let hint = ivars.hint.borrow();
                if !hint.is_empty() {
                    let small = theme::mono(11.0, Weight::Regular);
                    let size = theme::measure(&hint, &small);
                    theme::write(
                        &hint,
                        shape.origin.x + shape.size.width - 12.0 - size.width,
                        shape.origin.y + (shape.size.height - size.height) / 2.0,
                        &small,
                        &theme.tertiary(),
                    );
                }
                if ivars.toggle.get() {
                    theme::switch(
                        theme::rect(
                            shape.origin.x + shape.size.width - TRACK_WIDTH - 10.0,
                            shape.origin.y + (shape.size.height - TRACK_HEIGHT) / 2.0,
                            TRACK_WIDTH,
                            TRACK_HEIGHT,
                        ),
                        slid,
                        &theme,
                        enabled,
                    );
                }
            }
            Kind::Primary => self.draw_primary(&theme, shape, level, &title, dim, pulse),
            Kind::Quiet | Kind::Danger => {
                let danger = ivars.kind == Kind::Danger;
                let path = self.outline();
                theme.control().setFill();
                path.fill();
                if level > 0.0 {
                    if danger {
                        theme::solid(theme::DANGER, 0.14 * level).setFill();
                    } else {
                        theme.hover(level).setFill();
                    }
                    path.fill();
                }
                let rim = self.rim(shape);
                theme.hairline().setStroke();
                rim.stroke();
                let ink = if danger {
                    theme.tone(theme::DANGER)
                } else {
                    theme.text()
                };
                centered(&ink.colorWithAlphaComponent(dim), 13.0);
            }
        });
    }

    /// 面板里的一个账号：头像、名字（在运行的话后面一个绿点）、右边两个额度各用了多少，下面一行小字。
    /// `grave` 借来表示“照现在的速度撑不到重置”：那行小字用提醒的颜色。
    fn draw_account(&self, theme: &Theme, shape: NSRect, title: &str) {
        let ivars = self.ivars();
        let (x, y) = (shape.origin.x, shape.origin.y);
        theme::avatar(
            theme::rect(x + 10.0, y + 8.0, 22.0, 22.0),
            ivars.tint.get(),
            title,
        );
        let font = theme::font(13.0, Weight::Medium, false);
        let name = theme::middle(title, 14);
        theme::write(&name, x + 42.0, y + 4.0, &font, &theme.text());
        if ivars.live.get() {
            theme::solid(theme::LIVE, 1.0).setFill();
            NSBezierPath::bezierPathWithOvalInRect(theme::rect(
                x + 42.0 + theme::measure(&name, &font).width + 7.0,
                y + 10.0,
                6.0,
                6.0,
            ))
            .fill();
        }
        let hint = ivars.hint.borrow();
        let digits = theme::digits(11.0, Weight::Medium);
        theme::write(
            &hint,
            x + shape.size.width - 12.0 - theme::measure(&hint, &digits).width,
            y + 6.0,
            &digits,
            &*if ivars.strong.get() {
                theme.text()
            } else {
                theme.secondary()
            },
        );
        let detail = ivars.detail.borrow();
        theme::write(
            &detail,
            x + 42.0,
            y + 21.0,
            &theme::font(10.5, Weight::Regular, false),
            &*if ivars.grave.get() {
                theme.tone(theme::WARN)
            } else {
                theme.tertiary()
            },
        );
    }

    fn draw_row(&self, theme: &Theme, shape: NSRect, chosen: bool, level: f64, title: &str) {
        let ivars = self.ivars();
        // 选中的那块底色由列表垫在下面（它会从上一行滑过来），这里只管鼠标停着时的那一层。
        if !chosen && level > 0.0 {
            theme.hover(level).setFill();
            self.outline().fill();
        }
        let middle = shape.origin.y + shape.size.height / 2.0;
        theme::avatar(
            theme::rect(shape.origin.x + 8.0, middle - 11.0, 22.0, 22.0),
            ivars.tint.get(),
            title,
        );
        let ink = if chosen || level > 0.5 {
            theme.text()
        } else {
            theme.secondary()
        };
        let font = theme::font(13.0, Weight::Medium, false);
        let size = theme::measure(title, &font);
        theme::write(
            &theme::middle(title, 18),
            shape.origin.x + 40.0,
            middle - size.height / 2.0,
            &font,
            &ink,
        );
        // 这个账号两个额度里用得多的那个：小字，靠右，给绿点留着位置。余量最多的那个写得醒目一点。
        let hint = ivars.hint.borrow();
        if !hint.is_empty() {
            let small = theme::digits(11.0, Weight::Medium);
            let size = theme::measure(&hint, &small);
            let ink = if ivars.strong.get() {
                theme.text()
            } else {
                theme.tertiary()
            };
            theme::write(
                &hint,
                shape.origin.x + shape.size.width - 26.0 - size.width,
                middle - size.height / 2.0,
                &small,
                &ink,
            );
        }
        // 在运行的，右边一个绿点。
        if ivars.live.get() {
            theme::solid(theme::LIVE, 1.0).setFill();
            NSBezierPath::bezierPathWithOvalInRect(theme::rect(
                shape.origin.x + shape.size.width - 18.0,
                middle - 3.0,
                6.0,
                6.0,
            ))
            .fill();
        }
    }

    /// 主要的那个：一块白胶囊配深色的字（浅色外观里反过来），右边一个小箭头。
    /// 鼠标停着箭头往右挪一点；点完之后箭头飞出去，再从左边回来。
    fn draw_primary(
        &self,
        theme: &Theme,
        shape: NSRect,
        level: f64,
        title: &str,
        dim: f64,
        pulse: Option<f64>,
    ) {
        let path = self.outline();
        let grey = |value: f64| {
            // 带一点暖，和字的颜色是一家。
            objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(
                value,
                value * 0.986,
                value * 0.954,
                dim,
            )
        };
        // 上沿和下沿的灰度。鼠标停着的时候下沿提亮一点。深色外观里不到纯白：一大块纯白太刺眼。
        let (top, bottom) = if theme.dark {
            (0.89, 0.80 + 0.06 * level)
        } else {
            (0.20 + 0.05 * level, 0.09 + 0.05 * level)
        };
        theme::with_shadow(0.35 * dim, 2.0, 1.0, || {
            grey(bottom).setFill();
            path.fill();
        });
        if let Some(gradient) = NSGradient::initWithStartingColor_endingColor(
            NSGradient::alloc(),
            &grey(top),
            &grey(bottom),
        ) {
            gradient.drawInBezierPath_angle(&path, 90.0);
        }
        let ink = theme.inverse().colorWithAlphaComponent(dim);
        let font = theme::font(13.0, Weight::Medium, false);
        let size = theme::measure(title, &font);
        let (gap, arrow) = (7.0, 9.0);
        let x = shape.origin.x + (shape.size.width - size.width - gap - arrow) / 2.0;
        let middle = shape.origin.y + shape.size.height / 2.0;
        theme::write(title, x, middle - size.height / 2.0, &font, &ink);
        // 箭头：平时停在字后面；点完往右飞出去、褪掉，再从左边一点的地方滑回来、显出来。
        let (shift, alpha) = match pulse {
            Some(at) if at < 0.45 => (14.0 * at / 0.45, 1.0 - at / 0.45),
            Some(at) => (-8.0 * (1.0 - (at - 0.45) / 0.55), (at - 0.45) / 0.55),
            None => (2.0 * level, 1.0),
        };
        let left = x + size.width + gap + shift;
        let line = NSBezierPath::bezierPath();
        line.moveToPoint(NSPoint::new(left, middle));
        line.lineToPoint(NSPoint::new(left + arrow - 1.0, middle));
        line.moveToPoint(NSPoint::new(left + arrow - 4.5, middle - 3.5));
        line.lineToPoint(NSPoint::new(left + arrow - 1.0, middle));
        line.lineToPoint(NSPoint::new(left + arrow - 4.5, middle + 3.5));
        line.setLineWidth(1.5);
        line.setLineCapStyle(objc2_app_kit::NSLineCapStyle::Round);
        line.setLineJoinStyle(objc2_app_kit::NSLineJoinStyle::Round);
        ink.colorWithAlphaComponent(alpha * dim).setStroke();
        line.stroke();
    }

    /// 贴着边里面的那道细线。
    fn rim(&self, shape: NSRect) -> Retained<NSBezierPath> {
        let radius = shape.size.height / 2.0 - 0.5;
        let rim = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            theme::inset(shape, 0.5),
            radius,
            radius,
        );
        rim.setLineWidth(1.0);
        rim
    }
}

/// 探测用：把一次点击的过程按时间摆成一排排的画面，存成 PNG。每一行是一种按钮，从左到右是：
/// 平时、鼠标停着、按到底、刚松开、之后的两个时刻；开关和色块那两行是从关到开的六步。
pub fn motion_sheet(
    mtm: MainThreadMarker,
    dark: bool,
    out: &std::path::Path,
) -> Result<(), String> {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
        NSBackingStoreType, NSWindow, NSWindowStyleMask,
    };
    // 鼠标停着多少、按下去多少、点完之后走到哪。
    const FRAMES: [(f64, f64, Option<f64>); 6] = [
        (0.0, 0.0, None),
        (1.0, 0.0, None),
        (1.0, 1.0, None),
        (1.0, 0.3, Some(0.08)),
        (1.0, 0.0, Some(0.30)),
        (0.0, 0.0, Some(0.60)),
    ];
    const KINDS: [(Kind, &str, f64, f64); 8] = [
        (Kind::Primary, "Bring to Front", 176.0, 38.0),
        (Kind::Quiet, "Quit", 92.0, 38.0),
        (Kind::Danger, "Delete…", 108.0, 38.0),
        (Kind::Switch, "Border", 100.0, 30.0),
        (Kind::Swatch, "", 22.0, 22.0),
        (Kind::MenuRow, "Bring to Front", 176.0, 32.0),
        (Kind::Link, "Show in Finder", 96.0, 22.0),
        (Kind::Plain, "Delete…", 64.0, 30.0),
    ];
    let (step_x, step_y) = (204.0, 62.0);
    let whole = theme::rect(
        0.0,
        0.0,
        24.0 + step_x * FRAMES.len() as f64,
        24.0 + step_y * KINDS.len() as f64,
    );
    // SAFETY: 在主线程上（有 `mtm`），参数都是普通的值；窗口不显示，只用来给视图一个外观。
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            whole,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: 窗口由这个函数留着，不要它被关掉时自己释放。
    unsafe { window.setReleasedWhenClosed(false) };
    // SAFETY: AppKit 导出的两个常量，进程存续期间一直有效。
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name).ok_or("no such appearance")?;
    window.setAppearance(Some(&appearance));
    let canvas = window
        .contentView()
        .ok_or("the window has no content view")?;
    let target = NSObject::new();
    let tint = crate::look::PALETTE
        .get(1)
        .map_or(theme::ACCENT, |(_, color)| *color);
    for (row, (kind, title, wide, high)) in KINDS.iter().enumerate() {
        for (column, (hover, press, pulse)) in FRAMES.iter().enumerate() {
            let frame = theme::rect(
                24.0 + step_x * column as f64,
                whole.size.height - step_y * (row as f64 + 1.0) + (step_y - high) / 2.0 - 12.0,
                *wide,
                *high,
            );
            let button =
                GlowButton::new(mtm, title, *kind, frame, &target, objc2::sel!(description));
            button.set_tint(tint);
            let step = column as f64 / (FRAMES.len() - 1) as f64;
            match kind {
                Kind::Switch | Kind::Swatch => button.pose(0.0, 0.0, None, Some(step), 0.5),
                Kind::MenuRow => button.pose(1.0, 0.0, *pulse, None, 0.5),
                _ => button.pose(*hover, *press, *pulse, None, 0.3),
            }
            canvas.addSubview(&button);
        }
    }
    super::write_png(&canvas, if dark { 0.14 } else { 0.95 }, out)
}
