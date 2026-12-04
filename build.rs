//! 给界面程序（`claude-profiles-ui`）嵌一个最小的 Info.plist（放在 `__TEXT,__info_plist` 段里）。
//!
//! 界面进程是一个不在任何应用包里的可执行文件。系统替这种程序存偏好设置（比如菜单栏项被拖到了哪里）
//! 时用的是可执行文件的名字，而那正是 profile 的名字——会在 `~/Library/Preferences` 里留下
//! `<profile 名字>.plist`。嵌了这个之后它有一个固定的标识 `local.claude-profiles`，要存也只存到这一个域里。
//!
//! 包装应用里的那一份不受影响：在应用包里的可执行文件，系统认的是包自己的 `Info.plist`。

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo 总会给出 CARGO_MANIFEST_DIR");
    let plist = format!("{dir}/resources/embedded-info.plist");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={plist}");
    // 一个参数一行，不用 `-Wl,a,b,c` 的写法：路径里有逗号也不会被拆开。
    for arg in ["-sectcreate", "__TEXT", "__info_plist", plist.as_str()] {
        println!("cargo:rustc-link-arg-bin=claude-profiles-ui={arg}");
    }
}
