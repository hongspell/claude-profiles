//! 向窗口服务器要窗口列表。只读，不需要任何权限：位置、大小、所属进程、层级都是公开的，
//! 只有窗口标题要“屏幕录制”权限，这里不碰它。

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};

use crate::geom::Rect;
use crate::pause::Session;

/// 一个窗口的字典。系统给的是 CFDictionary，和 NSDictionary 是同一种对象。
type Entry = NSDictionary<NSString, AnyObject>;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// 返回值按“Copy 规则”归调用方所有。CFArray 和 NSArray 是同一种对象。
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *mut NSArray<Entry>;
    /// 字典得是 `CGRectCreateDictionaryRepresentation` 那种样子的；不是的话返回 false，不动 `rect`。
    fn CGRectMakeWithDictionaryRepresentation(dict: &NSDictionary, rect: *mut CGRect) -> bool;

    /// 返回值按“Copy 规则”归调用方所有。没有图形会话时是空指针。
    fn CGSessionCopyCurrentDictionary() -> *mut Entry;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayIsAsleep(display: u32) -> libc::boolean_t;

    static kCGWindowNumber: &'static NSString;
    static kCGWindowOwnerPID: &'static NSString;
    static kCGWindowOwnerName: &'static NSString;
    static kCGWindowLayer: &'static NSString;
    static kCGWindowBounds: &'static NSString;
    static kCGWindowAlpha: &'static NSString;
    static kCGWindowIsOnscreen: &'static NSString;
}

const ON_SCREEN_ONLY: u32 = 1 << 0;
const EXCLUDE_DESKTOP: u32 = 1 << 4;

/// 窗口服务器眼里的一个窗口。
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub pid: i32,
    /// 所属应用的名字。系统不一定给。
    pub owner: String,
    /// 层级。普通窗口是 0，菜单、Dock、浮动面板之类是别的值。
    pub layer: i32,
    /// 位置和大小，窗口服务器的坐标（原点在主屏左上角，y 向下）。
    pub bounds: Rect,
    pub alpha: f64,
    /// 此刻是不是显示在屏幕上（在当前空间里、没有最小化、所属应用没有隐藏）。
    pub on_screen: bool,
}

/// 此刻显示在屏幕上的所有窗口，从最前面到最后面。桌面图标之类不算。
pub fn on_screen() -> Option<Vec<WindowInfo>> {
    list(ON_SCREEN_ONLY | EXCLUDE_DESKTOP)
}

/// 所有窗口：别的空间里的、最小化的、隐藏的都算。比 `on_screen` 慢，别频繁调。
pub fn all() -> Option<Vec<WindowInfo>> {
    list(0)
}

/// 直接问系统此刻的状态：这个登录会话在不在前台、屏幕锁没锁、主屏是不是灭着。
/// 只用来发现“恢复”的通知漏了（见 `pause`），所以读不到的项一律按“没有这回事”算。
pub fn session() -> Option<Session> {
    // SAFETY: 没有参数，只读系统状态。
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    // SAFETY: 这个指针要么是空的，要么指着一个归我们所有（+1）的字典；交给 `Retained` 之后
    // 原始指针不再用，释放由 `Retained` 负责，正好一次。
    let entry = unsafe { Retained::from_raw(raw) }?;
    let flag = |key: &str| {
        entry
            .objectForKey(&NSString::from_str(key))
            .and_then(|value| value.downcast::<NSNumber>().ok())
            .is_some_and(|value| value.as_bool())
    };
    Some(Session {
        on_console: flag("kCGSSessionOnConsoleKey"),
        locked: flag("CGSSessionScreenIsLocked"),
        // SAFETY: 两个函数都只读系统状态；主屏的编号是系统刚给的。
        display_asleep: unsafe { CGDisplayIsAsleep(CGMainDisplayID()) } != 0,
    })
}

fn list(option: u32) -> Option<Vec<WindowInfo>> {
    // 第二个参数是“相对于哪个窗口”，只有某几个选项才用得上；这里用不上，给 0。
    // SAFETY: 两个参数都是普通的数；只读窗口服务器的状态。
    let raw = unsafe { CGWindowListCopyWindowInfo(option, 0) };
    // 没有图形会话时（比如纯 ssh 登录）拿到的是空指针。
    // SAFETY: 这个指针要么是空的，要么指着一个归我们所有（+1）的数组，里面每一项是一个窗口的字典；
    // 交给 `Retained` 之后原始指针不再用。
    let entries = unsafe { Retained::from_raw(raw) }?;
    Some(entries.iter().filter_map(|entry| parse(&entry)).collect())
}

fn parse(entry: &Entry) -> Option<WindowInfo> {
    // SAFETY: 这几个键是 CoreGraphics 导出的常量字符串，进程存续期间一直有效，这里只读。
    let (key_id, key_pid, key_owner, key_layer, key_bounds, key_alpha, key_on_screen) = unsafe {
        (
            kCGWindowNumber,
            kCGWindowOwnerPID,
            kCGWindowOwnerName,
            kCGWindowLayer,
            kCGWindowBounds,
            kCGWindowAlpha,
            kCGWindowIsOnscreen,
        )
    };
    let number = |key: &NSString| entry.objectForKey(key)?.downcast::<NSNumber>().ok();
    let id = number(key_id)?.as_u32();
    let pid = number(key_pid)?.as_i32();
    let layer = number(key_layer)?.as_i32();
    // 先确认它真是一个字典，再交给系统去解。
    let bounds = entry
        .objectForKey(key_bounds)?
        .downcast::<NSDictionary>()
        .ok()?;
    let mut rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(0.0, 0.0));
    // SAFETY: 第一个参数是一个活着的字典，第二个指向栈上一个有效的 `CGRect`，调用期间都不变。
    if !unsafe { CGRectMakeWithDictionaryRepresentation(&bounds, &mut rect) } {
        return None;
    }
    let owner = entry
        .objectForKey(key_owner)
        .and_then(|name| name.downcast::<NSString>().ok())
        .map(|name| name.to_string())
        .unwrap_or_default();
    Some(WindowInfo {
        id,
        pid,
        owner,
        layer,
        bounds: Rect::new(
            rect.origin.x,
            rect.origin.y,
            rect.size.width,
            rect.size.height,
        ),
        alpha: number(key_alpha).map_or(1.0, |alpha| alpha.as_f64()),
        // 不在屏幕上的窗口，这一项干脆没有。
        on_screen: number(key_on_screen).is_some_and(|on| on.as_bool()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_list_is_readable_and_consistent() {
        // 没有图形会话的环境里拿不到列表，这个测试就没有可查的东西。
        let Some(shown) = on_screen() else { return };
        let Some(everything) = all() else { return };
        assert!(everything.len() >= shown.len());
        for window in &shown {
            assert!(window.on_screen, "{window:?}");
            assert!(window.bounds.w >= 0.0 && window.bounds.h >= 0.0);
        }
        // 两次问之间窗口可能有来有去，所以不要求“屏幕上的每一个都在全量列表里”；
        // 但最前面的那几个里总该有对得上的。
        assert!(
            shown.is_empty()
                || shown
                    .iter()
                    .any(|window| everything.iter().any(|w| w.id == window.id))
        );
    }

    #[test]
    fn the_session_state_can_be_asked() {
        // 没有图形会话的环境里问不到，就没有可查的东西。问得到的时候，锁没锁、屏幕亮不亮要看
        // 跑测试的那一刻，这里定不了；能定的只有：拿得到窗口列表的会话，一定也问得到状态。
        if on_screen().is_some() {
            assert!(session().is_some());
        }
    }
}
