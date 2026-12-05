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
        "Usage:\n  profile create <name>\n  profile delete <name> [--with-data]\n  profile list\n  profile show <name>\n  profile set <name> color <#rrggbb|name> | border on|off | width 1-10 | label on|off | menu on|off | shortcut <keys>|none\n  launch <name>\n  plan <name>\n  check\n  helper install\n  helper uninstall\n  helper status\n  router install\n  router uninstall\n  router status\n  manager [install | uninstall]\n  route <link>…\n  probe claudes\n  probe args <pid>\n  probe files <pid>\n  probe singleton <data-folder>\n  probe watch-forks <seconds> [path-filter]\n  probe session\n  probe identity\n  probe windows [front | <pid>]\n  probe watch-windows <seconds> [pid…]\n  probe test-window <seconds> [setting…] [step…]\n  probe overlay <pid> <seconds> [key=value…]"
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
            println!(
                "Claude Profiles   {} (double-click to open; you can also drag it to the Dock)",
                app.display()
            );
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
            println!("Deleted the Claude Profiles app");
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("Can't delete the Claude Profiles app: {e}")),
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
    println!("Router app   {}", app.display());
    match claim::claim(&scheme, &app) {
        Ok(claim::Claimed::Kept) => println!("{scheme}:// links already go to it"),
        Ok(claim::Claimed::Took(before)) => {
            match &before {
                Some(before) => {
                    println!(
                        "{scheme}:// links now go to it (previously {})",
                        before.display()
                    )
                }
                None => println!("{scheme}:// links now go to it (no app handled them before)"),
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
                    println!(
                        "Note: Couldn't record the previous handler ({e}); uninstalling will not give the links back"
                    );
                }
            }
        }
        Err(e) => {
            return fail(format!(
                "The router app was created, but the system would not hand {scheme}:// to it: {e}"
            ));
        }
    }
    println!(
        "Claude sets {scheme}:// back to itself every time it starts; when it is started through claude-profiles, the guard takes it back for the router once Claude is up.\n\
         If another tool of this kind is also running (it claims the links too), the two will keep taking them from each other, so keep only one.\nLog          {}",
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
                "{} is not the router installed from this root folder; left it alone",
                app.display()
            ));
        }
        println!("The link router is not installed");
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
            Ok(_) => println!(
                "{scheme}:// links were given back to {}",
                previous.display()
            ),
            Err(e) => println!(
                "Note: Couldn't give {scheme}:// back to {}: {e}",
                previous.display()
            ),
        },
        (Ok(Some(now)), None) if now == app => {
            println!(
                "The system will pick another app for {scheme}:// links (the handler before the install was not recorded)"
            )
        }
        (Ok(_), _) => {
            println!("{scheme}:// links are not with the router right now; leaving them alone")
        }
        (Err(e), _) => println!("Note: Can't tell which app handles {scheme}:// now: {e}"),
    }
    if let Err(e) = router::remove(&places) {
        return fail(format!("Can't delete {}: {e}", app.display()));
    }
    let _ = std::fs::remove_file(&record);
    println!("Deleted {}", app.display());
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
            println!(
                "Router app   {} (handles {}://)",
                app.display(),
                conf.scheme
            );
            conf.scheme
        }
        None => {
            println!("Router app   not installed (to install it: claude-profiles router install)");
            match router::scheme_from_env() {
                Ok(scheme) => scheme,
                Err(e) => return fail(e),
            }
        }
    };
    match claim::handler(&scheme) {
        Ok(Some(now)) if now == app => println!("{scheme}://  now goes to the router"),
        Ok(Some(now)) => println!("{scheme}://  now goes to {}", now.display()),
        Ok(None) => println!("{scheme}://  no app handles it now"),
        Err(e) => println!("{scheme}://  can't tell: {e}"),
    }
    println!("Log          {}", Log::router(&places).path().display());
    ExitCode::SUCCESS
}

const HELPER_HINT: &str = "To install it: claude-profiles helper install";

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
            "Regenerated"
        } else {
            "Created"
        },
        profile.name()
    );
    println!(
        "  Wrapper app  {} (drag it to the Dock)",
        created.wrapper.display()
    );
    println!(
        "  Data folder  {}{}",
        profile.data_dir().display(),
        if created.had_data {
            " (existing data kept)"
        } else {
            ""
        }
    );
    println!(
        "  Copy         {}: {}",
        profile.copy_path().display(),
        created.copy
    );
    if let Some(note) = &created.copy_note {
        println!("               {note}");
    }
    println!(
        "  Auto-update  blocked ({})",
        profile.policy_dir().display()
    );
    println!(
        "  Appearance   {} (change with: profile set {} …)",
        created.look,
        profile.name()
    );
    if let Err(why) = tools::ui_program() {
        println!(
            "Note: {why}. Without it there are no window borders, name labels or menu bar items, and no alert when a launch from the Dock fails."
        );
    }
    println!(
        "Note: Claude Code's config folder is not separated. Every profile and the original share ~/.claude, and with it the same Claude Code command-line credentials."
    );
    if helper::running(&places.resettled()).is_none() {
        println!(
            "Tip: The background helper is not running. Nothing stops a copy that gets started without its arguments (for example by opening the copy's own icon). {HELPER_HINT}"
        );
    }
    ExitCode::SUCCESS
}

/// 看一个 profile 的外观设置。
fn show_look(name: &str) -> ExitCode {
    match Places::from_env().and_then(|places| manage::existing(&places, name)) {
        Ok(profile) => {
            println!("{name}: {}", look::load(&profile));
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
        return fail(format!("Can't save the appearance settings: {e}"));
    }
    println!("{name}: {look}");
    ExitCode::SUCCESS
}

fn delete(name: &str, with_data: bool) -> ExitCode {
    match Places::from_env().and_then(|places| manage::delete(&places, name, with_data)) {
        Ok(deleted) => {
            println!("Deleted the wrapper app and the copy of profile {name}");
            match deleted.data_kept {
                Some(dir) => println!(
                    "  The data is kept: {}\n  Creating a profile with the same name picks it up again; to delete it too, use profile delete {name} --with-data",
                    dir.display()
                ),
                None if with_data => println!("  The data folder and the log are deleted too"),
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
        "Original {}: {}",
        places.original.display(),
        bundle::Bundle::read(&places.original)
    );
    let listed = manage::list(&places);
    if listed.is_empty() {
        println!("No profiles yet");
    }
    let sources = audit::Sources::from_env().ok();
    for entry in listed {
        let state = if entry.wrapper {
            "ready"
        } else {
            "no wrapper app (deleted or not finished)"
        };
        let running = match entry.running {
            Some(pid) => format!("running, pid {pid}"),
            None => "not running".to_owned(),
        };
        let data = if entry.has_data {
            "has data"
        } else {
            "no data"
        };
        // 只给建好的 profile 做事后检查：只剩数据或只剩副本的名字没有什么可查的。
        let alerts = match (&sources, Profile::new(&places.root, &entry.name)) {
            (Some(sources), Ok(profile)) if entry.wrapper => audit::check(&profile, sources).len(),
            _ => 0,
        };
        let alerts = if alerts > 0 {
            format!("; alerts: {alerts} (see check)")
        } else {
            String::new()
        };
        println!(
            "{}\n  {state}; copy {}; {data}; {running}{alerts}",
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
        Err(e) => return fail(format!("Can't find this program's own path: {e}")),
    };
    let mut child = match guard::spawn(&me, &places, name, Stdio::piped()) {
        Ok(child) => child,
        Err(e) => return fail(format!("Can't start the guard: {e}")),
    };
    match hear(&mut child, |warning| eprintln!("Warning: {warning}")) {
        Verdict::Started(text) => {
            println!("{name}: {text}");
            ExitCode::SUCCESS
        }
        Verdict::Failed(text) => fail(format!(
            "{name} did not start: {text}\nLog: {}",
            log.path().display()
        )),
        Verdict::Silent => fail(format!(
            "{name}: The guard exited without reporting. Log: {}",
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
        return Verdict::Failed(
            "Can't start the thread that waits for the guard's report".to_owned(),
        );
    }
    told.recv_timeout(limit).unwrap_or_else(|_| {
        Verdict::Failed(format!(
            "The guard has not reported after {} seconds; it may be stuck",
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
            Verdict::Silent => "The guard exited without reporting".to_owned(),
        },
        Err(e) => format!("Can't start the guard: {e}"),
    };
    log.line(format_args!(
        "Launch from the wrapper app failed, showing an alert: {why}"
    ));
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
        log.line(format_args!("Can't show the alert: {why}"));
    }
    fail(format_args!("{text}\n(Can't show the alert: {why})"))
}

/// 和窗口有关的探测命令在界面程序里：原地换成它，参数原样带过去。
fn hand_to_ui(args: &[String]) -> ExitCode {
    match tools::ui_program() {
        Ok(program) => fail(format_args!(
            "Can't run {}: {}",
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
            eprintln!("The name {name:?} can't be used: {e}");
            return ExitCode::from(2);
        }
    };
    let seen = launch::observe(&profile, &places.original);
    println!(
        "profile {}\n  Wrapper app         {}\n  Data folder         {}\n  Copy                {}\n  Auto-update policy  {}\n  Lock                {}",
        profile.name(),
        wrapper::path(&places, &profile).display(),
        profile.data_dir().display(),
        profile.copy_path().display(),
        profile.policy_dir().display(),
        profile.lock_path().display(),
    );
    let running = match seen.running {
        Some(pid) => format!("yes, pid {pid}"),
        None => "no".to_owned(),
    };
    println!(
        "Observed\n  Running   {running}\n  Copy      {}\n  Original  {} ({})",
        seen.copy,
        seen.original,
        places.original.display(),
    );
    println!("Decision\n  {}", launch::decide(&seen));
    ExitCode::SUCCESS
}

/// 一个时刻写成本地时间。
fn when(time: SystemTime) -> String {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => ffi::local_time_at(since.as_secs() as i64),
        Err(_) => "before 1970".to_owned(),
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
        Some(pid) => println!("Background helper: running (pid {pid})"),
        None => {
            println!(
                "Background helper: not running. Nothing stops a copy started without its arguments. {HELPER_HINT}"
            )
        }
    }
    match (&sources.installer_state, audit::installer_state(&sources)) {
        (Some(path), Some(state)) => println!(
            "Installer state file {}\n  targets {}{}",
            path.display(),
            state.target.display(),
            state
                .written
                .map(|written| format!(", written {}", when(written)))
                .unwrap_or_default()
        ),
        (Some(path), None) => println!(
            "Installer state file {}\n  missing or unreadable right now",
            path.display()
        ),
        (None, _) => println!("Installer state file: location unknown (HOME is not set)"),
    }

    let names = manage::names(&places);
    if names.is_empty() {
        println!("No profiles yet");
    }
    for name in names {
        let Ok(profile) = Profile::new(&places.root, &name) else {
            continue;
        };
        let facts = audit::observe(&profile, &sources);
        let record = match &facts.cloned {
            Some(cloned) => format!(
                "clone recorded as {}{}",
                cloned.version,
                cloned
                    .at
                    .map(|at| format!(" ({})", when(at)))
                    .unwrap_or_default()
            ),
            None => "no clone record".to_owned(),
        };
        println!("{name}\n  copy {}; {record}", facts.copy);
        let findings = audit::examine(&facts);
        if findings.is_empty() {
            println!("  No problems found");
        }
        for finding in &findings {
            println!("  Alert: {finding}");
        }
        problems += findings.len();
    }

    let strays = helper::strays(&places);
    for (pid, name) in &strays {
        println!(
            "Alert: The copy of {name} is running without --user-data-dir (pid {pid}); it is using the default data folder"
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
    println!(
        "Installed the background helper (launchd job {})",
        agent.label
    );
    println!("  Job file   {}", agent.plist.display());
    println!(
        "  Program    {} (a copy of this build; reinstall after rebuilding)",
        agent.program.display()
    );
    for (key, value) in &installed.passed_on {
        println!("  Setting passed to the job   {key}={value}");
    }
    match installed.running {
        Some(pid) => {
            println!("  Running, pid {pid}; starts automatically at every login");
            ExitCode::SUCCESS
        }
        None => fail(
            "  launchd loaded the job, but the helper does not seem to be running. Check again with claude-profiles helper status, or see helper.log in the root folder",
        ),
    }
}

fn helper_uninstall() -> ExitCode {
    match Places::from_env().and_then(|places| agent::uninstall(&places)) {
        Ok(agent) => {
            println!(
                "Uninstalled the background helper (launchd job {}): the job file and its program are deleted, the log is kept",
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
    let have = |present: bool| if present { "present" } else { "missing" };
    println!("Background helper (launchd job {})", agent.label);
    println!(
        "  Job file   {} ({})",
        agent.plist.display(),
        have(status.plist_present)
    );
    println!(
        "  launchd    {}",
        if status.loaded {
            "loaded"
        } else {
            "not loaded"
        }
    );
    println!(
        "  Program    {} ({})",
        agent.program.display(),
        match status.program {
            agent::Program::Missing => "missing",
            agent::Program::Current => "same as this build",
            agent::Program::Different =>
                "differs from this build: if you rebuilt, run helper install again",
        }
    );
    println!("  Log        {}", Log::helper(&places).path().display());
    match status.running {
        Some(pid) => {
            println!("  Process    running, pid {pid}");
            ExitCode::SUCCESS
        }
        None => {
            println!("  Process    not running. {HELPER_HINT}");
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
            eprintln!("A background helper is already running; this one is exiting");
            ExitCode::SUCCESS
        }
        helper::Ended::LifetimeOver => ExitCode::SUCCESS,
        helper::Ended::Failed(why) => fail(format!("The background helper failed: {why}")),
    }
}
