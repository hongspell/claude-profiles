//! 链接路由的本体：收到一条链接，按 `route` 里的规则找到去处，递过去。
//!
//! 两种用法：作为路由应用被系统起来（链接是系统递来的），或者从命令行给链接（`route <链接>…`，排查用）。
//! 都是递完就退出，不常驻。

use std::cell::Cell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use super::chooser::{self, Picked};
use super::{alert, links, windows};
use crate::ffi;
use crate::log::Log;
use crate::procs;
use crate::profile::Profile;
use crate::route::{self, Dest, Known, Plan, Target};
use crate::router::Conf;
use crate::tools;
use crate::wrapper;

/// 被系统起来之后，这么久还没有链接递来就退出（比如有人在访达里双击了它）。
const NOTHING_CAME_SECS: f64 = 5.0;
/// 递完最后一条之后再留这么久：系统有时把几条链接分几次递来。
const LINGER_SECS: f64 = 1.0;
/// 要先启动一个 profile 时，等它出现最多等这么久。
const START_LIMIT: Duration = Duration::from_secs(90);
/// 它出现之后再等这么久才递：让它把收链接的那一套装好，也让监护进程来得及确认它用对了数据目录。
const START_SETTLE: Duration = Duration::from_millis(1500);
const POLL: Duration = Duration::from_millis(200);
/// 测试答案的前缀：后面是要在真的选择框里按下的按钮（或列表项）的标题。
const PRESS_PREFIX: &str = "press:";

pub struct Config {
    pub conf: Conf,
    pub log: Log,
    /// 测试用：要问人的时候不弹窗，直接按这个名字选（`cancel` 是取消）。
    pub answer: Option<String>,
    /// 测试用：只把可执行文件在这个目录下面的 Claude 算作“在运行”，别的看都不看。
    pub scope: Option<PathBuf>,
    /// 测试用：弹出来的框过这么多秒自己关掉。
    pub auto_close: Option<u64>,
}

struct Forwarder {
    config: Config,
    app: Retained<NSApplication>,
}

/// 作为路由应用运行：等系统把链接递来，递完就退出。
pub fn run_app(config: Config) -> ExitCode {
    let Some((mtm, app)) = super::start(NSApplicationActivationPolicy::Accessory) else {
        return ExitCode::FAILURE;
    };
    let forwarder = Rc::new(Forwarder {
        config,
        app: app.clone(),
    });
    // 每递来一批就加一；定时器到点时看这个数变没变，没变才退出。
    // 提示框开着的时候定时器照样走，所以还要看是不是正忙着。
    let batches = Rc::new(Cell::new(0u64));
    let busy = Rc::new(Cell::new(false));
    let leave_if_idle = {
        let batches = batches.clone();
        let busy = busy.clone();
        move |seen: u64, secs: f64| {
            let batches = batches.clone();
            let busy = busy.clone();
            let _ = super::after(secs, move || {
                if !busy.get() && batches.get() == seen {
                    std::process::exit(0);
                }
            });
        }
    };
    let _inbox = {
        let forwarder = forwarder.clone();
        let batches = batches.clone();
        let busy = busy.clone();
        let leave_if_idle = leave_if_idle.clone();
        links::listen(mtm, &app, move |urls| {
            batches.set(batches.get() + 1);
            busy.set(true);
            for url in &urls {
                forwarder.handle(url);
            }
            busy.set(false);
            leave_if_idle(batches.get(), LINGER_SECS);
        })
    };
    leave_if_idle(0, NOTHING_CAME_SECS);
    app.run();
    ExitCode::SUCCESS
}

/// 从命令行给链接：一条条递，都递到了才算成功。
pub fn run_once(config: Config, urls: &[&str]) -> ExitCode {
    let Some((_, app)) = super::start(NSApplicationActivationPolicy::Accessory) else {
        return ExitCode::FAILURE;
    };
    let forwarder = Forwarder { config, app };
    let mut all = true;
    for url in urls {
        all &= forwarder.handle(url);
    }
    if all {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

impl Forwarder {
    /// 处理一条链接。返回是不是递到了（人自己取消的也算没递到）。
    fn handle(&self, url: &str) -> bool {
        let conf = &self.config.conf;
        let log = &self.config.log;
        let shown = route::redact(url);
        if let Err(why) = route::check(url, &conf.scheme) {
            log.line(format_args!("Link {shown} not forwarded: {why}"));
            return false;
        }
        let known: Vec<Known> = wrapper::names(&conf.places)
            .into_iter()
            .filter_map(|name| {
                let profile = Profile::new(&conf.places.root, &name).ok()?;
                Some(Known {
                    data_dir: profile.data_dir(),
                    copy: profile.copy_path(),
                    name,
                })
            })
            .collect();
        let mut running = procs::claude_mains();
        if let Some(scope) = &self.config.scope {
            running.retain(|main| main.path.starts_with(scope));
        }
        // 不是我们的 profile 的那些，要验过签名才算去处：链接里可能有登录凭据，
        // 不能交给一个只是文件名叫 Claude 的程序。
        let original_team = tools::signing_team(conf.places.original.as_os_str());
        running.retain(|main| {
            let ok = known.iter().any(|profile| profile.owns(main))
                || self.trusted(main, original_team.as_deref());
            if !ok {
                log.line(format_args!(
                    "Not treating pid {} ({}) as a destination: it is not signed by the same team as the original",
                    main.pid,
                    main.path.display()
                ));
            }
            ok
        });
        let dests = route::destinations(&known, &running, &conf.places.original);
        let front: Vec<i32> = windows::on_screen()
            .unwrap_or_default()
            .iter()
            .map(|window| window.pid)
            .collect();
        let chosen = match route::plan(&dests, &front) {
            Plan::Nowhere => {
                log.line(format_args!("Link {shown} has nowhere to go"));
                return false;
            }
            Plan::Deliver(index) => index,
            Plan::Ask(default) => match self.ask(&shown, &dests, default) {
                Some(index) => index,
                None => {
                    log.line(format_args!(
                        "Link {shown}: asked where to send it, nothing was chosen"
                    ));
                    return false;
                }
            },
        };
        let dest = &dests[chosen];
        match self.deliver(dest, url) {
            Ok(how) => {
                log.line(format_args!("Link {shown} → {} ({how})", dest.label));
                true
            }
            Err(why) => {
                log.line(format_args!(
                    "Link {shown} → {} not delivered: {why}",
                    dest.label
                ));
                let _ = alert::show(
                    "This link couldn't be handed to Claude",
                    &format!("{shown}\n\nMeant for: {}\nReason: {why}", dest.label),
                    None,
                    self.config.auto_close,
                );
                false
            }
        }
    }

    /// 一个不属于我们任何 profile 的 Claude 主进程，可不可信。
    ///
    /// 原版有签名团队时（真的 Claude）：这个进程得是同一个团队签的，并且签名此刻还有效。
    /// 原版没有签名团队时（只有测试里的假 Claude 是这样）：只认原版那个应用包自己。
    fn trusted(&self, main: &procs::ClaudeMain, original_team: Option<&str>) -> bool {
        match original_team {
            Some(team) => {
                let target = OsString::from(format!("+{}", main.pid));
                tools::signing_team(&target).as_deref() == Some(team)
                    && tools::running_code_is_valid(main.pid)
            }
            None => {
                route::bundle_of(&main.path).as_deref() == Some(&*self.config.conf.places.original)
            }
        }
    }

    fn ask(&self, shown: &str, dests: &[Dest], default: usize) -> Option<usize> {
        // 测试的两种答法：直接给出去处的名字（不弹框），或者 `press:<标题>`（弹出真的框，替人按那个按钮）。
        let press = self
            .config
            .answer
            .as_deref()
            .and_then(|answer| answer.strip_prefix(PRESS_PREFIX));
        if let (Some(answer), None) = (&self.config.answer, press) {
            return dests.iter().position(|dest| &dest.label == answer);
        }
        let options: Vec<String> = dests.iter().map(|dest| dest.label.clone()).collect();
        let starting = dests.iter().all(|dest| dest.target.pid().is_none());
        let detail = if starting {
            format!(
                "{shown}\n\nNo Claude is running right now. The one you pick will be started first."
            )
        } else {
            shown.to_owned()
        };
        let question = chooser::Question {
            title: "Open this link with which Claude?",
            detail: &detail,
            options: &options,
            default,
            icon_of: Some(&self.config.conf.places.original),
        };
        match chooser::ask(&self.app, &question, self.config.auto_close, press) {
            Picked::Option(index) => Some(index),
            Picked::Cancelled | Picked::TimedOut => None,
        }
    }

    /// 递过去。成了就说是怎么递的。
    fn deliver(&self, dest: &Dest, url: &str) -> Result<&'static str, String> {
        let places = &self.config.conf.places;
        let flag = |dir: &std::path::Path| {
            let mut flag = OsString::from(procs::USER_DATA_DIR_FLAG);
            flag.push(dir);
            flag
        };
        match &dest.target {
            Target::Profile { name, pid } => {
                let profile = Profile::new(&places.root, name)
                    .map_err(|e| format!("The name can't be used: {e}"))?;
                let data_dir = profile.data_dir();
                let how = if pid.is_some() {
                    "running"
                } else {
                    self.start(&profile)?;
                    "started it first"
                };
                // 带着数据目录的参数：万一它恰好在这一刻退出了，系统新起的那个也不会用错数据目录。
                tools::open_url_in(&profile.copy_path(), url, &[flag(&data_dir)])?;
                Ok(how)
            }
            Target::Other {
                bundle,
                data_dir,
                pid,
            } => {
                if let Some(pid) = pid
                    && !ffi::pid_alive(*pid)
                {
                    return Err("It just exited".to_owned());
                }
                let args: Vec<OsString> = data_dir
                    .iter()
                    .map(|dir| flag(std::path::Path::new(dir)))
                    .collect();
                tools::open_url_in(bundle, url, &args)?;
                Ok(if pid.is_some() {
                    "running"
                } else {
                    "started it"
                })
            }
        }
    }

    /// 启动一个没在运行的 profile：打开它的包装应用，和点 Dock 图标一样，然后等它起来。
    fn start(&self, profile: &Profile) -> Result<(), String> {
        let places = &self.config.conf.places;
        let wrapper = places.wrapper_path(profile.name());
        if !wrapper.is_dir() {
            return Err(format!("Can't find its wrapper app {}", wrapper.display()));
        }
        tools::open_file(&wrapper)?;
        let data_dir = profile.data_dir();
        let begun = Instant::now();
        let pid = loop {
            if let Some(pid) = procs::running_with_data_dir(&data_dir) {
                break pid;
            }
            if begun.elapsed() >= START_LIMIT {
                return Err(format!(
                    "It still was not up after {} seconds; see its log",
                    START_LIMIT.as_secs()
                ));
            }
            std::thread::sleep(POLL);
        };
        std::thread::sleep(START_SETTLE);
        if !ffi::pid_alive(pid) {
            return Err("It came up and then exited; see its log".to_owned());
        }
        Ok(())
    }
}
