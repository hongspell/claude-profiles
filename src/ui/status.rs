//! 菜单栏项：一个带颜色的小圆点，上面是 profile 名字里的第一个英文字母或数字（没有就空着）；
//! 点开是一个小菜单。菜单里的字都是英文。
//!
//! 菜单里有：这是哪个 profile、它的 Claude 是哪个版本；需要人知道的事（关闭自更新失效的告警、
//! 原版已经是新版本、边框因为窗口太多被停用）；把它的 Claude 切到前台；边框和名字标签的开关。
//!
//! 这里只管“画成什么样、点了什么”。菜单里该写什么由叠加层现算了交过来（[`Content`]），
//! 点了哪一项也只是告诉它（[`Choice`]）。

use std::cell::{Cell, RefCell};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBezierPath, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSFontAttributeName, NSFontWeightSemibold, NSForegroundColorAttributeName, NSImage, NSMenu,
    NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem, NSStringDrawing,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSDictionary, NSPoint, NSRect, NSSize, NSString};

use crate::look::Color;

/// 徽标那张图的边长。
const BADGE: f64 = 18.0;
/// 圆点的直径。比图小一圈，和系统自己的菜单栏图标差不多大。
const DISC: f64 = 15.0;
const BADGE_FONT: f64 = 10.0;
/// 右上角“有事要看”的小圆点的直径。
const DOT: f64 = 6.0;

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

struct HandlerIvars {
    /// 菜单要打开了。
    opening: Box<dyn Fn()>,
    chosen: Box<dyn Fn(Choice)>,
}

define_class!(
    // SAFETY: NSObject 可以被子类化；这个类只多了几个方法，不实现 `Drop`。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HandlerIvars]
    struct Handler;

    impl Handler {
        #[unsafe(method(front:))]
        fn front(&self, _sender: Option<&AnyObject>) {
            (self.ivars().chosen)(Choice::Front);
        }

        #[unsafe(method(border:))]
        fn border(&self, _sender: Option<&AnyObject>) {
            (self.ivars().chosen)(Choice::Border);
        }

        #[unsafe(method(label:))]
        fn label(&self, _sender: Option<&AnyObject>) {
            (self.ivars().chosen)(Choice::Label);
        }
    }

    // SAFETY: 这个协议没有必须实现的方法。
    unsafe impl NSObjectProtocol for Handler {}

    // SAFETY: 只实现了一个可选方法，签名和协议里声明的一致。
    unsafe impl NSMenuDelegate for Handler {
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            (self.ivars().opening)();
        }
    }
);

impl Handler {
    fn new(
        mtm: MainThreadMarker,
        opening: Box<dyn Fn()>,
        chosen: Box<dyn Fn(Choice)>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars { opening, chosen });
        // SAFETY: `init` 是 NSObject 的指定初始化方法。
        unsafe { msg_send![super(this), init] }
    }
}

fn ns_color(color: Color) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(color.r) / 255.0,
        f64::from(color.g) / 255.0,
        f64::from(color.b) / 255.0,
        1.0,
    )
}

/// 画徽标：带颜色的圆点，中间一个字符（可以没有）；`attention` 时右上角多一个红点。
fn badge(letter: &str, color: Color, attention: bool) -> Retained<NSImage> {
    let letter = NSString::from_str(letter);
    let block = RcBlock::new(move |rect: NSRect| -> Bool {
        // 图可能被放大着画（探测用），所以尺寸都按这张图现在的大小算。
        let unit = rect.size.width / BADGE;
        let inset = (BADGE - DISC) / 2.0 * unit;
        let disc = NSRect::new(
            NSPoint::new(rect.origin.x + inset, rect.origin.y + inset),
            NSSize::new(DISC * unit, DISC * unit),
        );
        ns_color(color).setFill();
        NSBezierPath::bezierPathWithOvalInRect(disc).fill();

        // SAFETY: AppKit 导出的常量，只是一个数。
        let weight = unsafe { NSFontWeightSemibold };
        let font = NSFont::systemFontOfSize_weight(BADGE_FONT * unit, weight);
        let ink = if color.is_light() {
            NSColor::blackColor()
        } else {
            NSColor::whiteColor()
        };
        let font: &AnyObject = &font;
        let ink: &AnyObject = &ink;
        // SAFETY: AppKit 导出的两个常量字符串，进程存续期间一直有效。
        let keys = unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
        let attributes: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&keys, &[font, ink]);
        // SAFETY: 属性字典里的键和值的类型是这两个方法要的；这个块是系统在画这张图的时候调的，
        // 有当前的绘图上下文。
        unsafe {
            let size = letter.sizeWithAttributes(Some(&attributes));
            let at = NSPoint::new(
                rect.origin.x + (rect.size.width - size.width) / 2.0,
                // 大写字母和数字没有下伸部分，按整行高居中会显得偏低，往上提一点。
                rect.origin.y + (rect.size.height - size.height) / 2.0 + 0.5 * unit,
            );
            letter.drawAtPoint_withAttributes(at, Some(&attributes));
        }

        if attention {
            let dot = DOT * unit;
            let corner = NSPoint::new(
                rect.origin.x + rect.size.width - dot - 0.5 * unit,
                rect.origin.y + rect.size.height - dot - 0.5 * unit,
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
    let block = RcBlock::new(move |rect: NSRect| -> Bool {
        for (row, shade) in [(0.0, 0.16), (1.0, 0.93)] {
            NSColor::colorWithSRGBRed_green_blue_alpha(shade, shade, shade, 1.0).setFill();
            NSBezierPath::fillRect(NSRect::new(
                NSPoint::new(rect.origin.x, rect.origin.y + row * cell),
                NSSize::new(rect.size.width, cell),
            ));
            for (index, (letter, color)) in samples.iter().enumerate() {
                for (slot, attention) in [(0.0, false), (1.0, true)] {
                    let at = NSPoint::new(
                        rect.origin.x + ((index as f64) * 2.0 + slot) * cell + 4.0 * scale,
                        rect.origin.y + row * cell + 4.0 * scale,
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

pub struct Status {
    mtm: MainThreadMarker,
    item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    handler: Retained<Handler>,
    letter: String,
    /// 徽标现在画的是什么。没变就不重画。
    drawn: Cell<Option<(Color, bool)>>,
    /// 菜单现在写的是什么。没变就不重排。
    filled: RefCell<Option<Content>>,
}

impl Status {
    /// 在菜单栏放一项。`opening` 在菜单每次要打开之前被调一次，`chosen` 在点了某一项之后被调。
    ///
    /// `key` 用来让系统分开记每个 profile 的这一项被拖到了菜单栏的哪里。
    pub fn new(
        mtm: MainThreadMarker,
        letter: String,
        key: &str,
        opening: impl Fn() + 'static,
        chosen: impl Fn(Choice) + 'static,
    ) -> Self {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        item.setAutosaveName(Some(&NSString::from_str(key)));
        let menu = NSMenu::new(mtm);
        // 哪一项能点由我们说了算，不让系统按“有没有人响应”去猜。
        menu.setAutoenablesItems(false);
        let handler = Handler::new(mtm, Box::new(opening), Box::new(chosen));
        menu.setDelegate(Some(ProtocolObject::from_ref(&*handler)));
        item.setMenu(Some(&menu));
        Self {
            mtm,
            item,
            menu,
            handler,
            letter,
            drawn: Cell::new(None),
            filled: RefCell::new(None),
        }
    }

    pub fn show(&self, visible: bool) {
        if self.item.isVisible() != visible {
            self.item.setVisible(visible);
        }
    }

    /// 徽标用什么颜色、要不要“有事要看”的红点。
    pub fn badge(&self, color: Color, attention: bool) {
        if self.drawn.replace(Some((color, attention))) == Some((color, attention)) {
            return;
        }
        if let Some(button) = self.item.button(self.mtm) {
            button.setImage(Some(&badge(&self.letter, color, attention)));
        }
    }

    /// 把菜单排成 `content` 说的样子。
    pub fn fill(&self, content: &Content) {
        if self.filled.borrow().as_ref() == Some(content) {
            return;
        }
        self.menu.removeAllItems();
        self.menu.addItem(&self.plain(&content.title, None));
        for notice in &content.notices {
            self.menu
                .addItem(&self.plain(&format!("⚠︎ {}", notice.short), Some(notice.full.as_str())));
        }
        self.menu.addItem(&NSMenuItem::separatorItem(self.mtm));
        self.menu
            .addItem(&self.action("Bring to Front", sel!(front:), None, true));
        self.menu.addItem(&self.action(
            "Window Border",
            sel!(border:),
            Some(content.border),
            content.borders_allowed,
        ));
        self.menu.addItem(&self.action(
            "Name Label",
            sel!(label:),
            Some(content.label),
            content.borders_allowed,
        ));
        *self.filled.borrow_mut() = Some(content.clone());
    }

    /// 只是一行字，点不了。
    fn plain(&self, title: &str, tip: Option<&str>) -> Retained<NSMenuItem> {
        let item = self.item_with(title, None);
        item.setEnabled(false);
        if let Some(tip) = tip {
            item.setToolTip(Some(&NSString::from_str(tip)));
        }
        item
    }

    /// 能点的一项。`checked` 有值的话前面带一个勾（或者没有勾）。
    fn action(
        &self,
        title: &str,
        action: Sel,
        checked: Option<bool>,
        enabled: bool,
    ) -> Retained<NSMenuItem> {
        let item = self.item_with(title, Some(action));
        let target: &AnyObject = &self.handler;
        // SAFETY: 目标对象由 `self` 留着，和菜单项活得一样久；它实现了这个选择器，参数是一个对象。
        unsafe { item.setTarget(Some(target)) };
        if let Some(checked) = checked {
            item.setState(if checked {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        item.setEnabled(enabled);
        item
    }

    fn item_with(&self, title: &str, action: Option<Sel>) -> Retained<NSMenuItem> {
        // SAFETY: 标题和快捷键是有效的字符串；选择器（有的话）由 `Handler` 实现。
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                self.mtm.alloc(),
                &NSString::from_str(title),
                action,
                &NSString::new(),
            )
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
}
