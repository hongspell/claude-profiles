//! 全局快捷键：不管哪个程序在前台，按下去都叫到我们。
//!
//! 用的是 Carbon 的热键登记（`RegisterEventHotKey`）。它不要“输入监控”或“辅助功能”权限：
//! 系统只在登记的那一组键按下时通知我们，别的键我们一个也看不到。
//! 一个进程只登记一个，回调在主线程的事件循环里来。

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::rc::Rc;

use crate::look::Shortcut;

type Status = i32;

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type Handler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> Status;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        list: *const EventTypeSpec,
        data: *mut c_void,
        out: *mut *mut c_void,
    ) -> Status;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> Status;
    fn UnregisterEventHotKey(hot_key: *mut c_void) -> Status;
}

/// `'keyb'`：键盘类事件。
const CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
/// 热键按下。
const KIND_PRESSED: u32 = 5;
/// 我们自己的记号，随便四个字母。
const SIGNATURE: u32 = u32::from_be_bytes(*b"clpf");

const COMMAND: u32 = 0x0100;
const SHIFT: u32 = 0x0200;
const OPTION: u32 = 0x0800;
const CONTROL: u32 = 0x1000;

thread_local! {
    /// 按下之后做什么。回调没法带闭包，放在这儿让它来取。
    static ACTION: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
    /// 接收热键事件的那个处理函数装过没有。装一次就够，留到进程结束。
    static INSTALLED: RefCell<bool> = const { RefCell::new(false) };
}

unsafe extern "C" fn pressed(
    _call: *mut c_void,
    _event: *mut c_void,
    _data: *mut c_void,
) -> Status {
    // 先把闭包取出来再调：它里面要是换了快捷键，会回头改这个格子。
    let action = ACTION.with(|slot| slot.borrow().clone());
    if let Some(action) = action {
        action();
    }
    0
}

fn carbon_modifiers(keys: Shortcut) -> u32 {
    let mut bits = 0;
    for (held, bit) in [
        (keys.command, COMMAND),
        (keys.shift, SHIFT),
        (keys.option, OPTION),
        (keys.control, CONTROL),
    ] {
        if held {
            bits |= bit;
        }
    }
    bits
}

/// 一个登记着的全局快捷键。丢掉它就是注销。
pub struct HotKey {
    reference: *mut c_void,
}

impl HotKey {
    /// 登记。别的程序已经占了同一组键，或者系统不给，就返回系统的错误号。
    pub fn register(keys: Shortcut, action: impl Fn() + 'static) -> Result<Self, i32> {
        let installed = INSTALLED.with(|flag| *flag.borrow());
        if !installed {
            let spec = EventTypeSpec {
                class: CLASS_KEYBOARD,
                kind: KIND_PRESSED,
            };
            // SAFETY: 目标是本进程的事件目标；`spec` 在调用期间有效，系统自己拷一份；
            // `pressed` 是个普通函数，一直在。
            let status = unsafe {
                InstallEventHandler(
                    GetApplicationEventTarget(),
                    pressed,
                    1,
                    &spec,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status != 0 {
                return Err(status);
            }
            INSTALLED.with(|flag| *flag.borrow_mut() = true);
        }
        let mut reference = ptr::null_mut();
        // SAFETY: 参数都是数值；`reference` 是一个有效的输出位置。
        let status = unsafe {
            RegisterEventHotKey(
                u32::from(keys.code),
                carbon_modifiers(keys),
                EventHotKeyId {
                    signature: SIGNATURE,
                    id: 1,
                },
                GetApplicationEventTarget(),
                0,
                &mut reference,
            )
        };
        if status != 0 || reference.is_null() {
            return Err(status);
        }
        ACTION.with(|slot| *slot.borrow_mut() = Some(Rc::new(action)));
        Ok(Self { reference })
    }
}

impl Drop for HotKey {
    fn drop(&mut self) {
        // SAFETY: `reference` 是登记时系统给的，只注销这一次。
        let _ = unsafe { UnregisterEventHotKey(self.reference) };
        ACTION.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_map_to_the_carbon_bits() {
        let keys = Shortcut::parse("cmd+ctrl+opt+shift+k").expect("认得");
        assert_eq!(carbon_modifiers(keys), 0x1b00);
        let keys = Shortcut::parse("ctrl+opt+1").expect("认得");
        assert_eq!(carbon_modifiers(keys), 0x1800);
        assert_eq!(CLASS_KEYBOARD, 0x6b65_7962);
    }
}
