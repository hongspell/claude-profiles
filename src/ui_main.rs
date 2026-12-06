//! 界面程序：所有要用 AppKit 的事都在这里。不直接敲，由 `claude-profiles` 起它或者原地换成它。
//!
//!   claude-profiles-ui ui <名字> <pid> [--borders-off]   界面进程：边框、名字标签、菜单栏项，由监护进程起，跟着 Claude 走
//!   claude-profiles-ui alert <标题> <正文> [日志文件]    提示框：从 Dock 启动没成的时候，包装应用的主程序换成它来弹
//!   claude-profiles-ui probe session | identity | windows … | watch-windows … | test-window … | overlay …
//!
//! 和 `claude-profiles` 共用的那几个模块在这里只用到一部分，所以它们的“没用到”警告在这里关掉；
//! 有没有真的没人用的代码，由那边的编译把关。

mod advise;
#[allow(dead_code)]
mod audit;
#[allow(dead_code)]
mod bundle;
mod disk;
#[allow(dead_code)]
mod ffi;
mod geom;
#[allow(dead_code)]
mod log;
#[allow(dead_code)]
mod look;
mod manager;
mod pause;
#[allow(dead_code)]
mod procs;
#[allow(dead_code)]
mod profile;
mod route;
mod stats;
#[allow(dead_code)]
mod router;
#[cfg(test)]
mod testdir;
#[allow(dead_code)]
mod tools;
mod track;
mod ui;
mod usage;
#[allow(dead_code)]
mod wrapper;

use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use log::Log;
use profile::{Places, Profile};

/// 告诉界面进程“这次不许画边框”的参数。和监护进程那边（`attend`）说好的同一个词。
const BORDERS_OFF_FLAG: &str = "--borders-off";
/// 测试用：提示框过这么多秒自己关掉。
const ENV_ALERT_SECS: &str = "CLAUDE_PROFILES_ALERT_SECS";
/// 测试用：`route` 要问人的时候不弹窗，直接按这个名字选。
const ENV_ROUTE_ANSWER: &str = "CLAUDE_PROFILES_ROUTE_ANSWER";
/// 测试用：`route` 只把可执行文件在这个目录下面的 Claude 算作“在运行”。
const ENV_ROUTE_SCOPE: &str = "CLAUDE_PROFILES_ROUTE_SCOPE";
/// 改“协议由谁处理”时等系统答复的时限。
const CLAIM_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

fn main() -> ExitCode {
    let args: Result<Vec<String>, OsString> = std::env::args_os()
        .skip(1)
        .map(OsString::into_string)
        .collect();
    let Ok(args) = args else {
        return usage();
    };
    let words: Vec<&str> = args.iter().map(String::as_str).collect();

    // 作为路由应用的主程序被系统起来：有链接要递。
    if let Ok(me) = std::env::current_exe()
        && router::is_router(&me)
    {
        return route_from_bundle(&me);
    }

    // 作为管理界面应用包的主程序被系统起来。
    if let Ok(me) = std::env::current_exe()
        && manager::is_manager(&me)
    {
        return match manager::read_conf(&me) {
            Ok(places) => ui::manager::run(places),
            Err(e) => alert("Claude Profiles can't start", &e, None),
        };
    }

    match words.as_slice() {
        ["manager"] => match Places::from_env() {
            Ok(places) => ui::manager::run(places),
            Err(e) => fail(e),
        },
        ["route", urls @ ..] if !urls.is_empty() => route_from_command_line(urls),
        ["links", "handler", scheme] => links_handler(scheme),
        ["links", "claim", scheme, app] => links_claim(scheme, app),
        ["ui", name, pid, flags @ ..] => show_ui(name, pid, flags),
        ["icon", copy, original, color] => dress(copy, original, color),
        ["alert", title, text] => alert(title, text, None),
        ["alert", title, text, log] => alert(title, text, Some(Path::new(log))),
        ["probe", rest @ ..] => ui::inspect::run(rest).unwrap_or_else(usage),
        _ => usage(),
    }
}

/// 给一个副本设带颜色圆点的图标。监护进程在启动副本之前叫它（那个程序里没有 AppKit）。
fn dress(copy: &str, original: &str, color: &str) -> ExitCode {
    let Some(color) = look::Color::parse(color) else {
        return fail(format!("{color} is not a color"));
    };
    match ui::icon::dress(Path::new(copy), Path::new(original), color) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "This program is not meant to be run directly; see claude-profiles.\n  ui <name> <pid> [--borders-off]\n  manager\n  icon <copy> <original> <color>\n  alert <title> <text> [log-file]\n  route <link>…\n  links handler <scheme> | claim <scheme> <app-bundle>\n  probe session | identity | windows [front | <pid>] | watch-windows <seconds> [pid…] | test-window <seconds> [setting…] [step…] | overlay <pid> <seconds> [key=value…]"
    );
    ExitCode::from(2)
}

fn fail(why: impl std::fmt::Display) -> ExitCode {
    eprintln!("{why}");
    ExitCode::FAILURE
}

fn alert_secs() -> Option<u64> {
    std::env::var(ENV_ALERT_SECS).ok()?.parse().ok()
}

/// 路由应用被系统起来了：读出包里记着的东西，等链接递来。
fn route_from_bundle(me: &Path) -> ExitCode {
    let conf = match router::read_conf(me) {
        Ok(conf) => conf,
        Err(e) => return fail(e),
    };
    ui::forward::run_app(ui::forward::Config {
        log: Log::router(&conf.places),
        answer: router::test_setting(me, router::TEST_ANSWER),
        scope: router::test_setting(me, router::TEST_SCOPE).map(Into::into),
        auto_close: alert_secs(),
        conf,
    })
}

/// `route <链接>…`：不经过系统，直接按路由的规则把链接递出去。排查用。
fn route_from_command_line(urls: &[&str]) -> ExitCode {
    let conf = match Places::from_env().and_then(|places| {
        Ok(router::Conf {
            places,
            scheme: router::scheme_from_env()?,
        })
    }) {
        Ok(conf) => conf,
        Err(e) => return fail(e),
    };
    ui::forward::run_once(
        ui::forward::Config {
            log: Log::router(&conf.places),
            answer: std::env::var(ENV_ROUTE_ANSWER).ok(),
            scope: std::env::var_os(ENV_ROUTE_SCOPE).map(Into::into),
            auto_close: alert_secs(),
            conf,
        },
        urls,
    )
}

/// 系统现在把这个协议交给谁。只问不改。一行：应用包的路径，没有就是 `-`。
fn links_handler(scheme: &str) -> ExitCode {
    match ui::links::handler_of(scheme) {
        Some(app) => println!("{}", app.display()),
        None => println!("-"),
    }
    ExitCode::SUCCESS
}

/// 让系统以后把这个协议交给 `app`；已经是它了就什么都不做。
/// 输出一行：`kept`（本来就是），或者 `took <原来的处理者，没有就是 ->`。
fn links_claim(scheme: &str, app: &str) -> ExitCode {
    let app = Path::new(app);
    let before = ui::links::handler_of(scheme);
    if before.as_deref() == Some(app) {
        println!("kept");
        return ExitCode::SUCCESS;
    }
    match ui::links::set_handler(app, scheme, CLAIM_LIMIT) {
        Ok(()) => {
            match before {
                Some(before) => println!("took {}", before.display()),
                None => println!("took -"),
            }
            ExitCode::SUCCESS
        }
        Err(why) => fail(format!("Couldn't take over {scheme}://: {why}")),
    }
}

/// 弹一个提示框，等人点掉（或者到测试给的时限）。给了日志文件就多一个“打开日志”的按钮，
/// 结果也记进那个文件。退出码总是“失败”：弹它就是因为有事没成。
fn alert(title: &str, text: &str, log: Option<&Path>) -> ExitCode {
    let secs = std::env::var(ENV_ALERT_SECS)
        .ok()
        .and_then(|secs| secs.parse().ok());
    let answer = ui::alert::show(title, text, log.map(|_| "Open Log"), secs);
    if let Some(path) = log {
        let log = Log::at(path);
        log.line(format_args!(
            "Alert closed: {}",
            match answer {
                Some(ui::alert::Answer::Dismissed) => "OK clicked",
                Some(ui::alert::Answer::Second) => "Open Log clicked",
                Some(ui::alert::Answer::TimedOut) => "timed out and closed itself",
                None => "could not be shown",
            }
        ));
        if answer == Some(ui::alert::Answer::Second)
            && let Err(e) = tools::open_file(path)
        {
            log.line(format_args!("Can't open the log file: {e}"));
        }
    }
    ExitCode::FAILURE
}

/// 界面进程：给这个 profile 的 Claude（进程号 `pid`）画边框、放菜单栏项。由监护进程起，跟着 Claude 走。
fn show_ui(name: &str, pid: &str, flags: &[&str]) -> ExitCode {
    let Ok(pid) = pid.parse::<i32>() else {
        return usage();
    };
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    let profile = match Profile::new(&places.root, name) {
        Ok(profile) => profile,
        Err(e) => return fail(format!("The name {name:?} can't be used: {e}")),
    };
    let number = |key: &str| std::env::var(key).ok()?.parse::<u64>().ok();
    let pair = |key: &str| {
        let text = std::env::var(key).ok()?;
        let (a, b) = text.split_once(':')?;
        Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))
    };
    ui::overlay::run(ui::overlay::Config {
        pid,
        name: name.to_owned(),
        look: look::load(&profile),
        profile: Some(profile),
        sources: audit::Sources::from_env().ok(),
        places: Some(places.clone()),
        // 起我们的是监护进程：它不在了，我们也该走。
        parent: Some(ffi::parent_pid()),
        hangup: true,
        lifetime: number(ui::overlay::ENV_SECS),
        sink: ui::overlay::Sink::File(Log::for_profile(&places, name)),
        verbose: std::env::var(ui::overlay::ENV_VERBOSE).is_ok(),
        behavior: None,
        borders: !flags.contains(&BORDERS_OFF_FLAG),
        hooks: ui::overlay::Hooks {
            pause: pair(ui::overlay::ENV_TEST_PAUSE),
            // 漏窗口的钩子模拟的是边框出岔子：不许画边框的那一次不再漏。
            leak: pair(ui::overlay::ENV_TEST_LEAK)
                .filter(|_| !flags.contains(&BORDERS_OFF_FLAG))
                .map(|(at, count)| (at, count as usize)),
            deaf: std::env::var(ui::overlay::ENV_TEST_DEAF).is_ok(),
        },
    })
}
