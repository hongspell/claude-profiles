//! 自己画的按钮：胶囊形，带一圈光晕，鼠标停上去光更亮。
//!
//! 它还是一个真的 NSButton（只是不让系统画它）：点击、回车键、目标和动作、辅助功能里的“按钮”身份
//! 都是系统原来那一套，这里只换了长相。光晕要画在胶囊外面，所以视图比看得见的胶囊四周各大一圈。

use std::cell::Cell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBezierPath, NSButton, NSButtonType, NSControl, NSControlStateValueOn, NSEvent, NSResponder,
    NSTrackingArea, NSTrackingAreaOptions, NSView,
};
use objc2_foundation::{NSRect, NSString};

use super::theme::{self, Theme, Weight};
use crate::look::Color;

/// 胶囊四周留给光晕的地方。
pub const MARGIN: f64 = 12.0;
const TRACK_WIDTH: f64 = 34.0;
const TRACK_HEIGHT: f64 = 20.0;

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
}

pub struct Ivars {
    kind: Kind,
    hover: Cell<bool>,
    tint: Cell<Color>,
}

define_class!(
    // SAFETY: NSButton 可以被子类化；这个类只换了画法、多收了鼠标进出两个事件，不实现 `Drop`。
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

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            self.ivars().hover.set(true);
            NSView::setNeedsDisplay(self, true);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.ivars().hover.set(false);
            NSView::setNeedsDisplay(self, true);
        }
    }
);

impl GlowButton {
    /// `frame` 是看得见的那个胶囊（开关的话是轨道加字）的位置；视图自己会往外多占一圈。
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
            hover: Cell::new(false),
            tint: Cell::new(theme::ACCENT),
        });
        let outer = theme::inset(frame, -MARGIN);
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
        // 跟着“看得见的范围”走的跟踪区域：视图挪了、改了大小都不用重建。
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::ActiveAlways
            | NSTrackingAreaOptions::InVisibleRect;
        let owner: &AnyObject = &this;
        // SAFETY: 所有者是这个视图自己，它实现了鼠标进出的两个方法；跟踪区域由视图留着。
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

    /// 发什么颜色的光。主要按钮和开关跟着选中的 profile 的颜色走。
    pub fn set_tint(&self, tint: Color) {
        if self.ivars().tint.replace(tint) != tint {
            NSView::setNeedsDisplay(self, true);
        }
    }

    fn draw(&self) {
        let ivars = self.ivars();
        let theme = Theme::of(self, 1.0);
        let pill = theme::inset(self.bounds(), MARGIN);
        let enabled = self.isEnabled();
        let pressed = self.isHighlighted();
        let hover = ivars.hover.get() && enabled;
        let title = self.title().to_string();
        let dim = if enabled { 1.0 } else { 0.4 };

        if ivars.kind == Kind::Switch {
            let track = theme::rect(
                pill.origin.x,
                pill.origin.y + (pill.size.height - TRACK_HEIGHT) / 2.0,
                TRACK_WIDTH,
                TRACK_HEIGHT,
            );
            let on = self.state() == NSControlStateValueOn;
            theme::switch(track, on, ivars.tint.get(), &theme, enabled);
            let font = theme::font(13.0, Weight::Regular, false);
            let size = theme::measure(&title, &font);
            let ink = if hover {
                theme.text()
            } else {
                theme.secondary()
            };
            theme::write(
                &title,
                track.origin.x + TRACK_WIDTH + 9.0,
                pill.origin.y + (pill.size.height - size.height) / 2.0,
                &font,
                &ink.colorWithAlphaComponent(dim),
            );
            return;
        }

        let radius = pill.size.height / 2.0;
        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(pill, radius, radius);
        let rim = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            theme::inset(pill, 0.5),
            radius,
            radius,
        );
        rim.setLineWidth(1.0);
        let font = theme::font(13.0, Weight::Semibold, false);

        if ivars.kind == Kind::Primary {
            let tint = ivars.tint.get();
            let (alpha, blur) = match (enabled, pressed, hover) {
                (false, _, _) => (0.0, 0.0),
                (_, true, _) => (0.35, 8.0),
                (_, _, true) => (0.85, 16.0),
                _ => (0.50, 11.0),
            };
            theme::with_glow(tint, alpha, blur, || {
                theme::solid(tint, dim).setFill();
                path.fill();
            });
            if enabled {
                let shown = if pressed {
                    theme::shade(tint, -0.14)
                } else {
                    tint
                };
                theme::fill_gradient(&path, shown, true);
            }
            objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, 0.24 * dim)
                .setStroke();
            rim.stroke();
            let ink = if tint.is_light() {
                objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 0.85 * dim)
            } else {
                objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, dim)
            };
            theme::write_centered(&title, pill, &font, &ink);
            return;
        }

        let danger = ivars.kind == Kind::Danger;
        let glow = if danger { theme::DANGER } else { theme::ACCENT };
        if pressed {
            theme.selected().setFill();
        } else {
            theme.control().setFill();
        }
        path.fill();
        if hover {
            theme::with_glow(glow, 0.55, 10.0, || {
                theme::solid(glow, 0.75).setStroke();
                rim.stroke();
            });
        } else {
            theme.hairline().setStroke();
            rim.stroke();
        }
        let ink = if danger && hover {
            theme::solid(
                theme::shade(theme::DANGER, if theme.dark { 0.15 } else { -0.15 }),
                1.0,
            )
        } else {
            theme.text()
        };
        theme::write_centered(&title, pill, &font, &ink.colorWithAlphaComponent(dim));
    }
}
