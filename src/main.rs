//! 多账号 Claude 启动器。
//!
//!   claude-profiles profile create <名字>              建一个 profile（已有同名的就补齐并重新生成包装应用）
//!   claude-profiles profile delete <名字> [--with-data]  删包装应用和副本；加 --with-data 连数据一起删
//!   claude-profiles profile list
//!   claude-profiles profile show <名字>                看外观设置：颜色、边框、名字标签、菜单栏项
//!   claude-profiles profile set <名字> <项> <值>       改外观设置：color <#rrggbb|调色板里的名字>、
//!                                                      border on|off、width 1-10、label on|off、menu on|off
//!   claude-profiles launch <名字>                      启动；已在运行就只切到前台
//!   claude-profiles plan <名字>                        演练：现在启动会怎么处理（只看不做）
//!   claude-profiles check                              事后检查：关闭自更新有没有失效、有没有该拦而没拦的副本在跑
//!   claude-profiles helper install | uninstall | status  后台助手（拦下不带参数启动的副本）：装成登录时启动的任务、卸掉、看情况
//!   claude-profiles router install | uninstall | status  链接路由：接管 `claude://`，把链接交给正确的那个 Claude
//!   claude-profiles route <链接>…                      不经过系统，直接按路由的规则递一条链接（排查用）
//!   claude-profiles probe claudes | args <pid> | files <pid> | singleton <数据目录> | watch-forks <秒> [路径过滤]
//!   claude-profiles probe session | identity | windows [front | <pid>] | watch-windows <秒> [pid…]
//!   claude-profiles probe test-window <秒> [设置…] [步骤…] | overlay <pid> <秒> [键=值…]
//!
//! 同一个程序还有三个不直接敲的用法：放在包装应用里当它的主程序（从 Dock 点开时走这里）、
//! `guard <名字>`（监护进程，由前两者和后台助手在后台另起）、`helper run`（后台助手本体，由 launchd 启动）。
//!
//! 这个程序只依赖 libc，不带任何界面：监护进程和后台助手是常驻的，不该为了用不到的东西把 AppKit
//! 整个装进来。边框、名字标签、菜单栏项、提示框和看窗口的那几个探测命令都在旁边的另一个程序
//! `claude-profiles-ui` 里（`src/ui_main.rs`），要用的时候由这边起它或者原地换成它。

mod agent;
mod attend;
mod audit;
mod bundle;
mod claim;
mod copy;
mod ffi;
mod guard;
mod helper;
mod launch;
mod log;
mod look;
mod manage;
mod manager;
mod policy;
mod probe;
mod procs;
mod profile;
mod router;
#[cfg(test)]
mod testdir;
mod tools;
mod wrapper;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitCode, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use log::Log;
use profile::{Places, Profile};

fn main() -> ExitCode {
    let args: Result<Vec<String>, OsString> = std::env::args_os()
        .skip(1)
        .map(OsString::into_string)
        .collect();
    let Ok(args) = args else {
        return usage();
    };
    let words: Vec<&str> = args.iter().map(String::as_str).collect();

    // 作为包装应用的主程序被启动（Dock、Finder、open）。
    if let Ok(me) = std::env::current_exe()
        && wrapper::is_launcher(&me)
    {
        return match words.as_slice() {
            ["guard", name] => stand_guard(name),
            _ => from_wrapper(&me),
        };
    }

    match words.as_slice() {
        ["profile", "create", name] => create(name),
        ["profile", "delete", name] => delete(name, false),
        ["profile", "delete", name, "--with-data"] | ["profile", "delete", "--with-data", name] => {
            delete(name, true)
        }
        ["profile", "list"] => list(),
        ["profile", "show", name] => show_look(name),
        ["profile", "set", name, key, value] => set_look(name, key, value),
        ["launch", name] => launch_profile(name),
        ["guard", name] => stand_guard(name),
        ["plan", name] => plan(name),
        ["check"] => check(),
        ["helper", "install"] => helper_install(),
        ["helper", "uninstall"] => helper_uninstall(),
        ["helper", "status"] => helper_status(),
        ["helper", "run"] => helper_run(),
        ["router", "install"] => router_install(),
        ["router", "uninstall"] => router_uninstall(),
        ["router", "status"] => router_status(),
        ["manager", "install"] => manager_install(),
        ["manager", "uninstall"] => manager_uninstall(),
        ["manager"] | ["manager", "open"] => hand_to_ui(&["manager".to_owned()]),
        ["route", _, ..] => hand_to_ui(&args),
        [
            "probe",
            "session" | "identity" | "windows" | "watch-windows" | "test-window" | "overlay",
            ..,
        ] => hand_to_ui(&args),
        ["probe", rest @ ..] => probe::run(rest).unwrap_or_else(usage),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!(
        "用法:\n  profile create <名字>\n  profile delete <名字> [--with-data]\n  profile list\n  profile show <名字>\n  profile set <名字> color <#rrggbb|名字> | border on|off | width 1-10 | label on|off | menu on|off\n  launch <名字>\n  plan <名字>\n  check\n  helper install\n  helper uninstall\n  helper status\n  router install\n  router uninstall\n  router status\n  manager [install | uninstall]\n  route <链接>…\n  probe claudes\n  probe args <pid>\n  probe files <pid>\n  probe singleton <数据目录>\n  probe watch-forks <秒> [路径过滤]\n  probe session\n  probe identity\n  probe windows [front | <pid>]\n  probe watch-windows <秒> [pid…]\n  probe test-window <秒> [设置…] [步骤…]\n  probe overlay <pid> <秒> [键=值…]"
    );
    ExitCode::from(2)
}

fn fail(why: impl std::fmt::Display) -> ExitCode {
    eprintln!("{why}");
    ExitCode::FAILURE
}

/// 装链接路由：生成路由应用，让系统把链接交给它。之前由谁处理记下来，卸的时候还回去。
/// 装管理界面：在放包装应用的目录里生成 `Claude Profiles.app`。
fn manager_install() -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places.resettled(),
        Err(e) => return fail(e),
    };
    match manager::install(&places) {
        Ok(app) => {
            println!("管理界面   {}（双击打开，也可以拖进 Dock）", app.display());
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

fn manager_uninstall() -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    match manager::remove(&places) {
        Ok(()) => {
            println!("管理界面已删除");
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("删不掉管理界面：{e}")),
    }
}

fn router_install() -> ExitCode {
    let (places, scheme) = match Places::from_env()
        .and_then(|places| Ok((places.resettled(), router::scheme_from_env()?)))
    {
        Ok(found) => found,
        Err(e) => return fail(e),
    };
    let app = match router::install(&places, &scheme) {
        Ok(app) => app,
        Err(e) => return fail(e),
    };
    println!("路由应用   {}", app.display());
    match claim::claim(&scheme, &app) {
        Ok(claim::Claimed::Kept) => println!("{scheme}:// 链接本来就交给它"),
        Ok(claim::Claimed::Took(before)) => {
            match &before {
                Some(before) => {
                    println!("{scheme}:// 链接现在交给它（之前是 {}）", before.display())
                }
                None => println!("{scheme}:// 链接现在交给它（之前没有应用处理）"),
            }
            // 只记第一次的：重装时“之前”已经是我们自己或者被 Claude 抢走的那个，不是该还回去的。
            let record = router::previous_file(&places);
            if let Some(before) = before.filter(|before| *before != app)
                && !tools::exists(&record)
            {
                let saved = record
                    .parent()
                    .map_or(Ok(()), tools::private_dir)
                    .and_then(|()| std::fs::write(&record, before.as_os_str().as_encoded_bytes()));
                if let Err(e) = saved {
                    println!("注意：没能记下之前的处理者（{e}），卸载时不会还回去");
                }
            }
        }
        Err(e) => {
            return fail(format!(
                "路由应用建好了，但没能让系统把 {scheme}:// 交给它：{e}"
            ));
        }
    }
    println!(
        "Claude 每次启动都会把 {scheme}:// 设回它自己；经 claude-profiles 启动的，监护进程会在它起来之后替路由拿回来。\n\
         如果还开着别的同类工具（它也会去抢），两边会来回抢，请只留一个。\n日志       {}",
        Log::router(&places).path().display()
    );
    ExitCode::SUCCESS
}

/// 卸链接路由：链接还在它手里的话，还给装之前的那个应用；然后删掉路由应用。
fn router_uninstall() -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places.resettled(),
        Err(e) => return fail(e),
    };
    let app = router::path(&places);
    let Some(conf) = router::installed(&places) else {
        if tools::exists(&app) {
            return fail(format!(
                "{} 不是这个根目录装的路由，没有动它",
                app.display()
            ));
        }
        println!("没有装链接路由");
        return ExitCode::SUCCESS;
    };
    let scheme = &conf.scheme;
    let record = router::previous_file(&places);
    let previous = std::fs::read(&record)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_dir());
    match (claim::handler(scheme), previous) {
        (Ok(Some(now)), Some(previous)) if now == app => match claim::claim(scheme, &previous) {
            Ok(_) => println!("{scheme}:// 链接还给了 {}", previous.display()),
            Err(e) => println!("注意：没能把 {scheme}:// 还给 {}：{e}", previous.display()),
        },
        (Ok(Some(now)), None) if now == app => {
            println!("{scheme}:// 链接之后由系统另选一个应用处理（没有记下装之前是谁）")
        }
        (Ok(_), _) => println!("{scheme}:// 链接现在不在路由手里，不动它"),
        (Err(e), _) => println!("注意：查不了 {scheme}:// 现在由谁处理：{e}"),
    }
    if let Err(e) = router::remove(&places) {
        return fail(format!("删不掉 {}：{e}", app.display()));
    }
    let _ = std::fs::remove_file(&record);
    println!("已删除 {}", app.display());
    ExitCode::SUCCESS
}

fn router_status() -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places.resettled(),
        Err(e) => return fail(e),
    };
    let app = router::path(&places);
    let scheme = match router::installed(&places) {
        Some(conf) => {
            println!("路由应用   {}（管 {}://）", app.display(), conf.scheme);
            conf.scheme
        }
        None => {
            println!("路由应用   没有装（装上：claude-profiles router install）");
            match router::scheme_from_env() {
                Ok(scheme) => scheme,
                Err(e) => return fail(e),
            }
        }
    };
    match claim::handler(&scheme) {
        Ok(Some(now)) if now == app => println!("{scheme}://  现在交给路由"),
        Ok(Some(now)) => println!("{scheme}://  现在交给 {}", now.display()),
        Ok(None) => println!("{scheme}://  现在没有应用处理"),
        Err(e) => println!("{scheme}://  查不了：{e}"),
    }
    println!("日志       {}", Log::router(&places).path().display());
    ExitCode::SUCCESS
}

const HELPER_HINT: &str = "装上：claude-profiles helper install";

fn create(name: &str) -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    let created = match manage::create(&places, name) {
        Ok(created) => created,
        Err(e) => return fail(e),
    };
    let profile = &created.profile;
    println!(
        "{} profile {}",
        if created.existed {
            "已重新生成"
        } else {
            "已建好"
        },
        profile.name()
    );
    println!(
        "  包装应用   {}（把它拖进 Dock）",
        created.wrapper.display()
    );
    println!(
        "  数据目录   {}{}",
        profile.data_dir().display(),
        if created.had_data {
            "（里面已有数据，接着用）"
        } else {
            ""
        }
    );
    println!(
        "  副本       {}：{}",
        profile.copy_path().display(),
        created.copy
    );
    if let Some(note) = &created.copy_note {
        println!("             {note}");
    }
    println!("  自更新     已关闭（{}）", profile.policy_dir().display());
    println!(
        "  外观       {}（改：profile set {} …）",
        created.look,
        profile.name()
    );
    if let Err(why) = tools::ui_program() {
        println!(
            "注意：{why}。没有它就没有边框、名字标签、菜单栏项，从 Dock 启动失败时也弹不出提示。"
        );
    }
    println!(
        "注意：Claude Code 的配置目录没有分开，各 profile 和原版共用 ~/.claude，也就共用同一份 Claude Code 命令行凭据。"
    );
    if helper::running(&places.resettled()).is_none() {
        println!(
            "提示：后台助手没在跑。副本要是不带参数就被启动（比如直接点了副本自己的图标），现在没人拦。{HELPER_HINT}"
        );
    }
    ExitCode::SUCCESS
}

/// 看一个 profile 的外观设置。
fn show_look(name: &str) -> ExitCode {
    match Places::from_env().and_then(|places| manage::existing(&places, name)) {
        Ok(profile) => {
            println!("{name}：{}", look::load(&profile));
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// 改一个 profile 的外观设置里的一项。它正在运行的话，界面进程发现文件变了会马上换上。
fn set_look(name: &str, key: &str, value: &str) -> ExitCode {
    let profile = match Places::from_env().and_then(|places| manage::existing(&places, name)) {
        Ok(profile) => profile,
        Err(e) => return fail(e),
    };
    let mut look = look::load(&profile);
    if let Err(e) = look.set(key, value) {
        return fail(e);
    }
    if let Err(e) = look::save(&profile, &look) {
        return fail(format!("外观设置存不下来：{e}"));
    }
    println!("{name}：{look}");
    ExitCode::SUCCESS
}

fn delete(name: &str, with_data: bool) -> ExitCode {
    match Places::from_env().and_then(|places| manage::delete(&places, name, with_data)) {
        Ok(deleted) => {
            println!("已删除 profile {name} 的包装应用和副本");
            match deleted.data_kept {
                Some(dir) => println!(
                    "  数据还留着：{}\n  同名再建可以接回；要一起删，用 profile delete {name} --with-data",
                    dir.display()
                ),
                None if with_data => println!("  数据目录和日志也已删除"),
                None => {}
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

fn list() -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    println!(
        "原版 {}：{}",
        places.original.display(),
        bundle::Bundle::read(&places.original)
    );
    let listed = manage::list(&places);
    if listed.is_empty() {
        println!("还没有 profile");
    }
    let sources = audit::Sources::from_env().ok();
    for entry in listed {
        let state = if entry.wrapper {
            "已建好"
        } else {
            "没有包装应用（已删除或没建完）"
        };
        let running = match entry.running {
            Some(pid) => format!("运行中 pid {pid}"),
            None => "未运行".to_owned(),
        };
        let data = if entry.has_data {
            "有数据"
        } else {
            "无数据"
        };
        // 只给建好的 profile 做事后检查：只剩数据或只剩副本的名字没有什么可查的。
        let alerts = match (&sources, Profile::new(&places.root, &entry.name)) {
            (Some(sources), Ok(profile)) if entry.wrapper => audit::check(&profile, sources).len(),
            _ => 0,
        };
        let alerts = if alerts > 0 {
            format!("；告警 {alerts} 条（用 check 看）")
        } else {
            String::new()
        };
        println!(
            "{}\n  {state}；副本{}；{data}；{running}{alerts}",
            entry.name, entry.copy
        );
    }
    ExitCode::SUCCESS
}

/// 命令行启动：起监护进程，等它说完启动阶段的结果，然后就返回；监护进程留在后台直到 Claude 退出。
fn launch_profile(name: &str) -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    if let Err(e) = manage::existing(&places, name) {
        return fail(e);
    }
    let log = Log::for_profile(&places, name);
    let me = match std::env::current_exe() {
        Ok(me) => me,
        Err(e) => return fail(format!("取不到自己的路径：{e}")),
    };
    let mut child = match guard::spawn(&me, &places, name, Stdio::piped()) {
        Ok(child) => child,
        Err(e) => return fail(format!("起不了监护进程：{e}")),
    };
    match hear(&mut child, |warning| eprintln!("警告：{warning}")) {
        Verdict::Started(text) => {
            println!("{name}：{text}");
            ExitCode::SUCCESS
        }
        Verdict::Failed(text) => fail(format!(
            "{name} 没有启动：{text}\n日志：{}",
            log.path().display()
        )),
        Verdict::Silent => fail(format!(
            "{name}：监护进程没有回话就结束了。日志：{}",
            log.path().display()
        )),
    }
}

/// 监护进程对这次启动的说法。
enum Verdict {
    Started(String),
    Failed(String),
    /// 什么结果都没说就结束了。
    Silent,
}

/// 听监护进程说完启动阶段的话：先是若干行 `warn …`（事后检查发现的问题），最后一行 `ok …` 或 `err …`。
/// 听到结果就返回，不等它退出——启动成了的话它要一直守到 Claude 退出。
fn hear(child: &mut Child, warn: impl FnMut(&str)) -> Verdict {
    // 读不到就当它什么都没说。
    match child.stdout.take() {
        Some(out) => hear_from(out, warn),
        None => Verdict::Silent,
    }
}

/// 从包装应用启动时最多等监护进程这么久。正常的启动（等上一个实例退干净、克隆副本、确认数据目录生效）
/// 加起来远不到这个数；超过了就是它卡住了，得让点 Dock 图标的人知道，而不是让包装应用一直挂着。
const HEAR_LIMIT: Duration = Duration::from_secs(180);

/// 和 [`hear`] 一样，但有时限。到时限还没有结果就当作失败（监护进程不动它，它也许只是慢）。
fn hear_within(child: &mut Child, limit: Duration) -> Verdict {
    let Some(out) = child.stdout.take() else {
        return Verdict::Silent;
    };
    let (tell, told) = std::sync::mpsc::channel();
    let listening = std::thread::Builder::new().spawn(move || {
        let _ = tell.send(hear_from(out, |_| {}));
    });
    if listening.is_err() {
        return Verdict::Failed("起不了等监护进程回话的线程".to_owned());
    }
    told.recv_timeout(limit).unwrap_or_else(|_| {
        Verdict::Failed(format!(
            "监护进程过了 {} 秒还没有回话，可能卡住了",
            limit.as_secs()
        ))
    })
}

fn hear_from(out: ChildStdout, mut warn: impl FnMut(&str)) -> Verdict {
    for line in BufReader::new(out).lines().map_while(Result::ok) {
        if let Some(text) = line.strip_prefix("warn ") {
            warn(text);
        } else if let Some(text) = line.strip_prefix("ok ") {
            return Verdict::Started(text.to_owned());
        } else if let Some(text) = line.strip_prefix("err ") {
            return Verdict::Failed(text.to_owned());
        } else {
            break;
        }
    }
    Verdict::Silent
}

/// 从包装应用启动：读出自己是哪个 profile，起监护进程，等它说完启动阶段的结果。
///
/// 成了就马上退出，一个窗口都不建——这个进程不留着，之后再点 Dock 图标又是一次全新的启动，
/// 是切到前台还是新起一个由监护进程决定。没成就弹一个提示框说明原因：从 Dock 点开的人看不到命令行，
/// 也不会想到去翻日志。
fn from_wrapper(me: &Path) -> ExitCode {
    let conf = match wrapper::read_conf(me) {
        Ok(conf) => conf,
        Err(e) => return alert("This profile can't start", &e, None),
    };
    let name = &conf.name;
    let log = Log::for_profile(&conf.places, name);
    let why = match guard::spawn(me, &conf.places, name, Stdio::piped()) {
        // 警告不在这里弹：它们已经在日志和告警记录里，菜单栏项也会显示。
        Ok(mut child) => match hear_within(&mut child, HEAR_LIMIT) {
            Verdict::Started(_) => return ExitCode::SUCCESS,
            Verdict::Failed(text) => text,
            Verdict::Silent => "监护进程没有回话就结束了".to_owned(),
        },
        Err(e) => format!("起不了监护进程：{e}"),
    };
    log.line(format_args!("从包装应用启动没有成，弹出提示：{why}"));
    alert(
        &format!("{name} couldn't start"),
        &format!("{why}\n\nLog: {}", log.path().display()),
        Some(&log),
    )
}

/// 弹提示框。这个程序自己不带界面：原地换成旁边的界面程序去弹（还是同一个进程），
/// 所以换成了就不会回到这里；回到这里说明没换成。
fn alert(title: &str, text: &str, log: Option<&Log>) -> ExitCode {
    let why = match tools::ui_program() {
        Ok(program) => {
            let mut command = Command::new(program);
            command.arg("alert").arg(title).arg(text);
            if let Some(log) = log {
                command.arg(log.path());
            }
            command.exec().to_string()
        }
        Err(e) => e,
    };
    if let Some(log) = log {
        log.line(format_args!("提示框弹不出来：{why}"));
    }
    fail(format_args!("{text}\n（提示框弹不出来：{why}）"))
}

/// 和窗口有关的探测命令在界面程序里：原地换成它，参数原样带过去。
fn hand_to_ui(args: &[String]) -> ExitCode {
    match tools::ui_program() {
        Ok(program) => fail(format_args!(
            "运行不了 {}：{}",
            program.display(),
            Command::new(&program).args(args).exec()
        )),
        Err(e) => fail(e),
    }
}

/// 监护进程。启动阶段往标准输出说话：先是事后检查发现的问题，每条一行 `warn …`；
/// 然后是结果，一行 `ok …` 或 `err …`。之后不再往那里写任何东西：等这一行的人读完就走了。
fn stand_guard(name: &str) -> ExitCode {
    // 脱离启动我们的那个会话：终端关掉、包装应用的进程退出，都不影响监护。
    let _ = ffi::new_session();
    let say = |status: &str, text: &dyn std::fmt::Display| {
        let line = format!("{status} {text}").replace('\n', " ");
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    };
    let set_up = Places::from_env().and_then(|places| Ok((places, guard::Settings::from_env()?)));
    let (places, settings) = match set_up {
        Ok(set_up) => set_up,
        Err(e) => {
            say("err", &e);
            return ExitCode::FAILURE;
        }
    };
    let started = guard::run(
        &places,
        name,
        &settings,
        &|finding| say("warn", finding),
        |result| match result {
            Ok(started) => say("ok", started),
            Err(failure) => say("err", failure),
        },
    );
    if started {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// 演练：看一遍现在的事实，说出启动这个 profile 会做什么。不建目录、不克隆、不启动。
fn plan(name: &str) -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    let profile = match Profile::new(&places.root, name) {
        Ok(profile) => profile,
        Err(e) => {
            eprintln!("名字 {name:?} 不能用：{e}");
            return ExitCode::from(2);
        }
    };
    let seen = launch::observe(&profile, &places.original);
    println!(
        "profile {}\n  包装应用   {}\n  数据目录   {}\n  副本       {}\n  自更新开关 {}\n  锁         {}",
        profile.name(),
        wrapper::path(&places, &profile).display(),
        profile.data_dir().display(),
        profile.copy_path().display(),
        profile.policy_dir().display(),
        profile.lock_path().display(),
    );
    let running = match seen.running {
        Some(pid) => format!("是，pid {pid}"),
        None => "否".to_owned(),
    };
    println!(
        "看到的\n  已在运行 {running}\n  副本     {}\n  原版     {}（{}）",
        seen.copy,
        seen.original,
        places.original.display(),
    );
    println!("决定\n  {}", launch::decide(&seen));
    ExitCode::SUCCESS
}

/// 一个时刻写成本地时间。
fn when(time: SystemTime) -> String {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => ffi::local_time_at(since.as_secs() as i64),
        Err(_) => "1970 年以前".to_owned(),
    }
}

/// 事后检查：关闭自更新有没有失效，有没有该拦而没拦的副本在跑。只看不动。发现问题时退出码是 1。
fn check() -> ExitCode {
    let set_up = Places::from_env().and_then(|places| Ok((places, audit::Sources::from_env()?)));
    let (places, sources) = match set_up {
        Ok(set_up) => set_up,
        Err(e) => return fail(e),
    };
    let mut problems = 0;

    match helper::running(&places) {
        Some(pid) => println!("后台助手 在跑（pid {pid}）"),
        None => {
            println!("后台助手 没在跑：不带参数启动的副本现在没人拦。{HELPER_HINT}")
        }
    }
    match (&sources.installer_state, audit::installer_state(&sources)) {
        (Some(path), Some(state)) => println!(
            "安装器状态文件 {}\n  目标是 {}{}",
            path.display(),
            state.target.display(),
            state
                .written
                .map(|written| format!("，写于 {}", when(written)))
                .unwrap_or_default()
        ),
        (Some(path), None) => println!("安装器状态文件 {}\n  现在没有，或者读不懂", path.display()),
        (None, _) => println!("安装器状态文件 不知道在哪（没有 HOME）"),
    }

    let names = manage::names(&places);
    if names.is_empty() {
        println!("还没有 profile");
    }
    for name in names {
        let Ok(profile) = Profile::new(&places.root, &name) else {
            continue;
        };
        let facts = audit::observe(&profile, &sources);
        let record = match &facts.cloned {
            Some(cloned) => format!(
                "克隆时记下的是 {}{}",
                cloned.version,
                cloned
                    .at
                    .map(|at| format!("（{}）", when(at)))
                    .unwrap_or_default()
            ),
            None => "没有克隆记录".to_owned(),
        };
        println!("{name}\n  副本{}；{record}", facts.copy);
        let findings = audit::examine(&facts);
        if findings.is_empty() {
            println!("  没有发现问题");
        }
        for finding in &findings {
            println!("  告警：{finding}");
        }
        problems += findings.len();
    }

    let strays = helper::strays(&places);
    for (pid, name) in &strays {
        println!(
            "告警：{name} 的副本没带 --user-data-dir 就在跑（pid {pid}），它用的是默认数据目录"
        );
    }
    problems += strays.len();

    if problems == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn helper_install() -> ExitCode {
    let installed = match Places::from_env().and_then(|places| agent::install(&places)) {
        Ok(installed) => installed,
        Err(e) => return fail(e),
    };
    let agent = &installed.agent;
    println!("已装上后台助手（launchd 任务 {}）", agent.label);
    println!("  任务文件   {}", agent.plist.display());
    println!(
        "  程序       {}（现在这份程序的副本；重新编译之后要重装）",
        agent.program.display()
    );
    for (key, value) in &installed.passed_on {
        println!("  带进任务环境的设置   {key}={value}");
    }
    match installed.running {
        Some(pid) => {
            println!("  已在跑，pid {pid}；以后每次登录自动启动");
            ExitCode::SUCCESS
        }
        None => fail(
            "  launchd 已装载这个任务，但没有看到助手在跑。用 claude-profiles helper status 再看一次，或者看根目录下的 helper.log",
        ),
    }
}

fn helper_uninstall() -> ExitCode {
    match Places::from_env().and_then(|places| agent::uninstall(&places)) {
        Ok(agent) => {
            println!(
                "已卸掉后台助手（launchd 任务 {}）：任务文件和那份程序已删除，日志留着",
                agent.label
            );
            ExitCode::SUCCESS
        }
        Err(e) => fail(e),
    }
}

/// 后台助手的情况。它在跑时退出码是 0，没在跑是 1。
fn helper_status() -> ExitCode {
    let places = match Places::from_env() {
        Ok(places) => places,
        Err(e) => return fail(e),
    };
    let status = match agent::status(&places) {
        Ok(status) => status,
        Err(e) => return fail(e),
    };
    let agent = &status.agent;
    let have = |present: bool| if present { "有" } else { "没有" };
    println!("后台助手（launchd 任务 {}）", agent.label);
    println!(
        "  任务文件   {}（{}）",
        agent.plist.display(),
        have(status.plist_present)
    );
    println!(
        "  launchd    {}",
        if status.loaded {
            "已装载"
        } else {
            "没有装载"
        }
    );
    println!(
        "  程序       {}（{}）",
        agent.program.display(),
        match status.program {
            agent::Program::Missing => "没有",
            agent::Program::Current => "和现在这份一样",
            agent::Program::Different => "和现在这份不一样：重新编译过的话，重跑 helper install",
        }
    );
    println!("  日志       {}", Log::helper(&places).path().display());
    match status.running {
        Some(pid) => {
            println!("  进程       在跑，pid {pid}");
            ExitCode::SUCCESS
        }
        None => {
            println!("  进程       没在跑。{HELPER_HINT}");
            ExitCode::FAILURE
        }
    }
}

/// 后台助手本体。平时由 launchd 启动，一直跑到被结束；也可以手动在前台跑。
fn helper_run() -> ExitCode {
    let set_up = Places::from_env().and_then(|places| Ok((places, helper::Settings::from_env()?)));
    let (places, settings) = match set_up {
        Ok(set_up) => set_up,
        Err(e) => return fail(e),
    };
    match helper::run(&places, &settings) {
        // 正常退出：launchd 不会因此重新拉起。
        helper::Ended::AlreadyRunning => {
            eprintln!("已经有一个后台助手在跑，这一个退出");
            ExitCode::SUCCESS
        }
        helper::Ended::LifetimeOver => ExitCode::SUCCESS,
        helper::Ended::Failed(why) => fail(format!("后台助手出错：{why}")),
    }
}
