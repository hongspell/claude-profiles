//! 端到端测试用的假 Claude。
//!
//! 监护进程只从外面看 Claude 的三件事：可执行文件在 `X.app/Contents/MacOS/Claude`、
//! 命令行里有没有 `--user-data-dir=`、它开着哪里的文件。这个程序只做到这三件事为止，不建窗口。
//!
//! 行为由它自己包里 `Contents/Resources/` 下的文件决定，所以克隆出来的副本和“原版”行为一致：
//!
//! - `open-elsewhere`：内容是一个目录。不理 `--user-data-dir`，改在那个目录里开文件。
//! - `lifetime-secs`：最多活多少秒（默认 60）。到点自己退出，测试中断了也不会留下进程。
//! - `relaunch-after-ms`：起来这么多毫秒之后“应用内重启”一次，做法照着 Electron：起包里的辅助程序
//!   （`Contents/Frameworks/Claude Helper.app/…`，就是这个程序的另一份），带上 `--type=relauncher`
//!   和 `---` 后面的原命令行，然后自己退出；辅助程序等它退干净，再把新的主进程拉起来（新的进程组）。
//!   重启出来的那个不会再重启。
//! - `relaunch-drops-flag`：有这个文件的话，重启出来的那个不带 `--user-data-dir=`。
//! - `accept-urls`：有这个文件的话，像真的应用那样跑事件循环、收系统递来的链接，收到一条就在
//!   `<数据目录>/fake-claude.urls` 里记一行（没带数据目录参数的，记到这个文件内容指的目录下的 `bare.urls`）。
//!   这时它也会应答系统的“切到前台”。仍然不建窗口。

use std::fs::File;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_LIFETIME_SECS: u64 = 60;
const DATA_DIR_FLAG: &str = "--user-data-dir=";
const RELAUNCHER: &str = "--type=relauncher";
const SEPARATOR: &str = "---";
/// 重启出来的主进程带着这个参数，凭它知道自己不用再重启。
const RELAUNCHED: &str = "--fake-relaunched";
/// 收链接的那段代码和路由用的是同一份。
#[path = "../../src/ui/links.rs"]
#[allow(dead_code)]
mod links;

const HELPER: &str = "Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper";

fn main() {
    let args: Vec<String> = std::env::args_os()
        .filter_map(|arg| arg.into_string().ok())
        .collect();
    if args.get(1).map(String::as_str) == Some(RELAUNCHER) {
        relaunch(&args[2..]);
        return;
    }

    let contents = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.to_owned()));
    let setting = |name: &str| {
        let text = std::fs::read_to_string(contents.as_ref()?.join("Resources").join(name)).ok()?;
        Some(text.trim().to_owned())
    };
    let from_flag = args
        .iter()
        .find_map(|arg| arg.strip_prefix(DATA_DIR_FLAG).map(PathBuf::from));
    let urls_file = match (&from_flag, setting("accept-urls")) {
        (Some(dir), Some(_)) => Some(dir.join("fake-claude.urls")),
        (None, Some(dir)) if !dir.is_empty() => Some(PathBuf::from(dir).join("bare.urls")),
        _ => None,
    };
    let dir = setting("open-elsewhere").map(PathBuf::from).or(from_flag);
    // 一直开着，直到退出：真 Claude 也是这样一直开着数据目录里的数据库文件。
    let _held: Option<File> = dir.and_then(|dir| {
        std::fs::create_dir_all(&dir).ok()?;
        File::create(dir.join("fake-claude.open")).ok()
    });

    let relaunch_after = setting("relaunch-after-ms").and_then(|text| text.parse::<u64>().ok());
    if let (Some(ms), Some(contents)) = (relaunch_after, &contents)
        && !args.iter().any(|arg| arg == RELAUNCHED)
    {
        std::thread::sleep(Duration::from_millis(ms));
        hand_over(contents, &args, setting("relaunch-drops-flag").is_some());
        // 交代完就退出，像真的那样。
        return;
    }

    let lifetime = setting("lifetime-secs")
        .and_then(|text| text.parse().ok())
        .unwrap_or(DEFAULT_LIFETIME_SECS);
    match urls_file {
        Some(file) => accept_urls(&file, lifetime),
        None => std::thread::sleep(Duration::from_secs(lifetime)),
    }
}

/// 跑事件循环收链接，到时限退出。
fn accept_urls(file: &Path, lifetime: u64) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(lifetime));
        std::process::exit(0);
    });
    let Some(mtm) = MainThreadMarker::new() else {
        std::process::exit(4);
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let file = file.to_owned();
    let _inbox = links::listen(mtm, &app, move |urls| {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let opened = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file);
        if let Ok(mut out) = opened {
            for url in urls {
                let _ = writeln!(out, "{url}");
            }
        }
    });
    app.run();
}

/// 主进程这一头：起重启助手，把“之后用什么命令行拉起新的”交给它。
fn hand_over(contents: &Path, args: &[String], drop_flag: bool) {
    let Ok(exe) = std::env::current_exe() else {
        std::process::exit(3);
    };
    let spawned = Command::new(contents.join(HELPER))
        .arg(RELAUNCHER)
        .arg(format!("--parent={}", std::process::id()))
        .arg(SEPARATOR)
        .arg(exe)
        .args(
            args.iter()
                .skip(1)
                .filter(|arg| !(drop_flag && arg.starts_with(DATA_DIR_FLAG))),
        )
        .arg(RELAUNCHED)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if spawned.is_err() {
        std::process::exit(3);
    }
}

/// 重启助手这一头。参数是 `--parent=<老的主进程> --- <可执行文件> <它的参数…>`。
fn relaunch(args: &[String]) {
    let parent = args
        .first()
        .and_then(|arg| arg.strip_prefix("--parent="))
        .and_then(|text| text.parse::<u32>().ok());
    let Some((exe, rest)) = args
        .iter()
        .position(|arg| arg == SEPARATOR)
        .and_then(|at| args[at + 1..].split_first())
    else {
        std::process::exit(2);
    };
    // 等老的主进程退出：它一退出，我们的父进程就不再是它。最多等 10 秒，免得留下进程。
    let begun = Instant::now();
    while parent.is_some_and(|parent| std::os::unix::process::parent_id() == parent)
        && begun.elapsed() < Duration::from_secs(10)
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    // 真的重启助手就是这样起新的主进程的：新的进程组，输出丢掉；起完自己就退出。
    let _ = Command::new(exe)
        .args(rest)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}
