//! 后台助手：拦下“从我们的副本启动、命令行里却没有 `--user-data-dir`”的 Claude。
//!
//! 这样的 Claude 会去用默认数据目录，也就是原版那个账号的数据，而 Claude 自己不拦重复启动。
//! 它出现的途径：把运行中的副本固定在 Dock 上以后直接点它、
//! 登录时系统恢复上次开着的应用、崩溃对话框里点“重新打开”、关闭自更新失效后安装器装完拉起。
//! 这些都是系统（launchd）直接启动的进程。
//!
//! 做法：kqueue 盯 launchd 的 fork，再跟踪它每个新孩子的 exec；认出这样的主进程就结束它，
//! 然后另起一个监护进程，按平常的启动流程带参数重开这个 profile。顺带每隔一阵做一次事后检查（`audit`）。
//!
//! 只认系统启动的进程：某个进程自己起的子进程（哪怕用的是副本的主程序）不动。
//!
//! 这里不建任何窗口，也不调用 AppKit。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use crate::audit::{self, Finding};
use crate::ffi;
use crate::guard;
use crate::log::Log;
use crate::manage;
use crate::procs;
use crate::profile::{self, Places, Profile};
use crate::tools;

pub const ENV_LIFETIME_SECS: &str = "CLAUDE_PROFILES_HELPER_SECS";
pub const ENV_AUDIT_SECS: &str = "CLAUDE_PROFILES_AUDIT_SECS";

/// 隔多久做一次事后检查，并把进程表整个扫一遍（补上助手启动之前就在跑的、和事件里漏掉的）。
const AUDIT_EVERY: Duration = Duration::from_secs(300);
/// 动手之前隔这么久再看一遍，两遍一致才算数，并且以第二遍为准。
/// 进程换可执行文件的那一瞬间，路径、命令行、进程组可能还没全定下来；
/// 而一个刚启动的 Claude 在这点时间里还来不及碰数据目录。
const SETTLE: Duration = Duration::from_millis(20);
/// 启动不到这么久的直接强杀：它还没写过什么，越早没了越好。更久的先请它退出，让它把手里的数据收好。
const FRESH: Duration = Duration::from_secs(2);
const TERM_GRACE: Duration = Duration::from_secs(3);
const KILL_WAIT: Duration = Duration::from_secs(2);
/// 同一个 profile 在这段时间里最多重开这么多次。超过了说明有什么东西在反复启动它，
/// 那时只结束、不再重开：绝不能变成“拦一个、开一个”的循环。
const REOPEN_WINDOW: Duration = Duration::from_secs(60);
const MAX_REOPENS: usize = 3;
/// 上一个助手可能正在退出（重装的时候），拿不到锁时等一等再下结论。
const LOCK_TRIES: u32 = 30;
const LOCK_PAUSE: Duration = Duration::from_millis(100);
/// 还有没收回的子进程时，最多隔这么久醒一次去收。
const REAP_EVERY: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
const LAUNCHD: i32 = 1;

/// 可以调的东西。平时都用默认值，测试时用环境变量改。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 活这么久就自己退出。只给测试用：测试中断了也不会留下一个助手。
    pub lifetime: Option<Duration>,
    pub audit_every: Duration,
    pub sources: audit::Sources,
}

impl Settings {
    pub fn from_env() -> Result<Self, String> {
        let seconds = |key: &str| {
            std::env::var(key)
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
                .filter(|&secs| secs > 0)
                .map(Duration::from_secs)
        };
        Ok(Self {
            lifetime: seconds(ENV_LIFETIME_SECS),
            audit_every: seconds(ENV_AUDIT_SECS).unwrap_or(AUDIT_EVERY),
            sources: audit::Sources::from_env()?,
        })
    }
}

/// 助手是怎么结束的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// 已经有一个在跑，这一个让开。
    AlreadyRunning,
    /// 测试设的寿命到了。
    LifetimeOver,
    Failed(String),
}

pub fn lock_path(places: &Places) -> PathBuf {
    places.root.join("helper.lock")
}

/// 正在跑的后台助手的 pid。只读：不去碰那把锁，免得正好挡住一个刚要启动的助手。
pub fn running(places: &Places) -> Option<i32> {
    let pid: i32 = std::fs::read_to_string(lock_path(places))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    // 锁文件里的 pid 可能是很久以前的，那个号码现在也许归了别的进程：命令行对得上才算。
    let args = ffi::pid_args(pid)?;
    let is_helper = args.get(1).is_some_and(|arg| arg == "helper")
        && args.get(2).is_some_and(|arg| arg == "run");
    (ffi::pid_alive(pid) && is_helper).then_some(pid)
}

/// 现在正在跑的、该拦而没拦的进程：系统启动的、从我们的副本运行、没带数据目录参数的主进程。
/// 给 `check` 用，只看不动。
pub fn strays(places: &Places) -> Vec<(i32, String)> {
    let copies = copies_dir(places);
    procs::claude_mains()
        .into_iter()
        .filter_map(|claude| {
            let seen = Reading::take(claude.pid)?;
            match classify(&seen.path, &seen.args, seen.by_system, &copies) {
                Seen::Stray { name } => Some((claude.pid, name)),
                _ => None,
            }
        })
        .collect()
}

/// 看一个进程得出的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    /// 不是我们副本的主进程。
    NotOurs,
    /// 是某个副本的主进程，带着数据目录参数。
    Proper { name: String },
    /// 用的是某个副本的主程序、没带参数，但不是系统启动的：某个进程自己起的子进程。
    Child { name: String },
    /// 系统启动的某个副本的主进程，命令行里没有 `--user-data-dir`。
    Stray { name: String },
}

/// 这个可执行文件是不是某个副本的主程序（`<副本目录>/<名字>.app/Contents/MacOS/Claude`）；是的话返回名字。
/// 渲染进程等辅助程序在 `Contents/Frameworks/` 下面，不匹配；克隆中途的临时目录名字以点开头，也不算。
fn copy_owner(path: &Path, copies: &Path) -> Option<String> {
    let mut parts = path.strip_prefix(copies).ok()?.components();
    let bundle = parts.next()?.as_os_str().to_str()?;
    if parts.as_path() != Path::new(procs::MAIN_BINARY_SUFFIX) {
        return None;
    }
    let name = bundle.strip_suffix(".app")?;
    profile::validate_name(name).ok()?;
    Some(name.to_owned())
}

fn classify(path: &Path, args: &[String], by_system: bool, copies: &Path) -> Seen {
    match copy_owner(path, copies) {
        None => Seen::NotOurs,
        Some(name) if procs::user_data_dir(args).is_some() => Seen::Proper { name },
        Some(name) if by_system => Seen::Stray { name },
        Some(name) => Seen::Child { name },
    }
}

/// 某一刻看一个进程看到的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reading {
    path: PathBuf,
    args: Vec<String>,
    started: Option<u64>,
    by_system: bool,
}

impl Reading {
    /// 只有“可执行文件叫 `Contents/MacOS/Claude`、命令行读得到”的进程才有读数。
    fn take(pid: i32) -> Option<Self> {
        let path = ffi::pid_path(pid)?;
        // 绝大多数进程在这里就排除了，不用再读命令行。
        if !path.ends_with(procs::MAIN_BINARY_SUFFIX) {
            return None;
        }
        // 命令行读不到、或者是空的：证明不了它没带参数，不动它。
        let args = ffi::pid_args(pid).filter(|args| !args.is_empty())?;
        Some(Self {
            path,
            args,
            started: ffi::pid_start_micros(pid),
            by_system: procs::launched_by_system(pid),
        })
    }

    /// 两次看到的是不是同一个进程、同一个程序、同一条命令行。
    /// “是不是系统启动的”不在比较之列：进程组可能晚一步才定下来，那一项以后一次为准。
    fn same_image_as(&self, other: &Self) -> bool {
        self.path == other.path && self.args == other.args && self.started == other.started
    }
}

/// 防止“拦一个、开一个”变成循环的闸。
#[derive(Debug, Default)]
struct Brake {
    reopened: HashMap<String, Vec<Instant>>,
}

impl Brake {
    /// 这个 profile 现在还许不许重开。许的话记一笔。
    fn allow(&mut self, name: &str, now: Instant) -> bool {
        let times = self.reopened.entry(name.to_owned()).or_default();
        times.retain(|&earlier| now.duration_since(earlier) < REOPEN_WINDOW);
        if times.len() >= MAX_REOPENS {
            return false;
        }
        times.push(now);
        true
    }
}

struct Helper<'a> {
    places: &'a Places,
    settings: &'a Settings,
    log: Log,
    me: PathBuf,
    brake: Brake,
    /// 已经记过一笔“不管”的进程（pid 加启动时刻），免得同一个进程记两遍。
    noted: HashSet<(i32, Option<u64>)>,
    /// 我们另起的监护进程。它们退出之后要收回，不然会留下僵尸进程。
    guards: Vec<Child>,
    /// 每个 profile 上次报过的问题，同样的问题不重复报。
    reported: HashMap<String, Vec<Finding>>,
}

/// 后台助手的全过程。平时一直跑到被结束为止。
pub fn run(places: &Places, settings: &Settings) -> Ended {
    if let Err(e) = tools::private_dir(&places.root) {
        return Ended::Failed(format!("Can't create {}: {e}", places.root.display()));
    }
    // 根目录现在一定在了，换成真实路径：系统报上来的进程路径、包装应用里记的根目录都是真实路径。
    let places = &places.resettled();
    let log = Log::helper(places);
    let _lock = match take_lock(places) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            log.line("A background helper is already running; this one is exiting");
            return Ended::AlreadyRunning;
        }
        Err(e) => return Ended::Failed(format!("Can't take the background helper's lock: {e}")),
    };
    let me = match std::env::current_exe() {
        Ok(me) => me,
        Err(e) => return Ended::Failed(format!("Can't find this program's own path: {e}")),
    };
    let watch = match ffi::ProcWatch::new(LAUNCHD) {
        Ok(watch) => watch,
        Err(e) => return Ended::Failed(format!("Can't watch launchd's forks: {e}")),
    };
    log.line(format_args!(
        "Background helper started: watching the copies in {}",
        copies_dir(places).display()
    ));
    match (
        &settings.sources.installer_state,
        audit::installer_state(&settings.sources),
    ) {
        (Some(path), Some(state)) => log.line(format_args!(
            "Installer state file {}: targets {}",
            path.display(),
            state.target.display()
        )),
        (Some(path), None) => log.line(format_args!(
            "Installer state file {}: missing or unreadable right now",
            path.display()
        )),
        (None, _) => log.line("Installer state file location unknown (HOME is not set)"),
    }

    let mut helper = Helper {
        places,
        settings,
        log,
        me,
        brake: Brake::default(),
        noted: HashSet::new(),
        guards: Vec::new(),
        reported: HashMap::new(),
    };
    let begun = Instant::now();
    let mut known: HashSet<i32> = ffi::all_pids().into_iter().collect();
    // launchd 这一刻已有的孩子也跟踪起来：其中可能有刚 fork 出来、还没换成应用程序的，
    // 那种进程下面的扫描看不出来，之后的 fork 事件里也不会再出现。
    for &pid in &known {
        if maybe_from_launchd(pid) {
            let _ = watch.track(pid);
        }
    }
    // 助手起来之前就已经在跑的（登录时系统恢复应用，可能比我们早一步）。
    helper.sweep();
    helper.audit();
    let mut last_audit = Instant::now();

    loop {
        if let Some(lifetime) = settings.lifetime
            && begun.elapsed() >= lifetime
        {
            helper
                .log
                .line("Reached its set lifetime; the background helper is exiting");
            return Ended::LifetimeOver;
        }
        if last_audit.elapsed() >= settings.audit_every {
            helper.sweep();
            helper.audit();
            last_audit = Instant::now();
        }
        helper.reap();

        let wait = helper.next_wait(begun.elapsed(), last_audit.elapsed());
        match watch.wait(wait.as_millis() as u64) {
            Ok(Some(ffi::ProcEvent::Fork)) => {
                let current: HashSet<i32> = ffi::all_pids().into_iter().collect();
                for &pid in current.difference(&known) {
                    // 只跟踪可能是 launchd 自己孩子的。看得出父进程是别人的那些，按规则不归我们管，
                    // 不值得为它们每个都多醒两次。
                    // 已经退出的会注册失败，忽略。注册之前就换完可执行文件的，这里补看一次。
                    if maybe_from_launchd(pid) && watch.track(pid).is_ok() {
                        helper.consider(pid);
                    }
                }
                known = current;
            }
            Ok(Some(ffi::ProcEvent::Exec(pid))) => helper.consider(pid),
            Ok(Some(ffi::ProcEvent::Exit(pid))) => {
                known.remove(&pid);
                helper.noted.retain(|&(noted, _)| noted != pid);
            }
            Ok(None) => {}
            Err(e) => {
                helper
                    .log
                    .line(format_args!("Waiting for process events failed: {e}"));
                return Ended::Failed(format!("Waiting for process events failed: {e}"));
            }
        }
    }
}

/// 这个进程可能是 launchd 的孩子：父进程是 launchd，或者读不到它的信息。
///
/// 读不到的必须算上：launchd 刚 fork 出来的进程起初是 root 身份（那时它还是 `xpcproxy`），
/// 我们读不了它；要等它换成应用程序、同时换成用户身份之后才读得到，而那一刻正是我们要等的 exec。
fn maybe_from_launchd(pid: i32) -> bool {
    ffi::pid_parent_and_group(pid).is_none_or(|(parent, _)| parent == LAUNCHD)
}

/// 拿后台助手的锁，并把自己的 pid 写进去（给 `running` 看）。别人拿着时返回 `Ok(None)`。
fn take_lock(places: &Places) -> std::io::Result<Option<File>> {
    for attempt in 0..LOCK_TRIES {
        if attempt > 0 {
            std::thread::sleep(LOCK_PAUSE);
        }
        if let Some(mut lock) = tools::try_lock(&lock_path(places))? {
            lock.set_len(0)?;
            lock.rewind()?;
            writeln!(lock, "{}", std::process::id())?;
            return Ok(Some(lock));
        }
    }
    Ok(None)
}

/// 副本目录的真实路径。系统报上来的进程路径是真实路径，要用同一种写法才比得上。
/// 每次现取：助手可能在这个目录建出来之前就启动了。
fn copies_dir(places: &Places) -> PathBuf {
    let dir = places.root.join("Copies.noindex");
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

fn age_of(pid: i32) -> Option<Duration> {
    let started = ffi::pid_start_micros(pid)?;
    Some(Duration::from_micros(
        procs::now_micros().saturating_sub(started),
    ))
}

fn millis(age: Option<Duration>) -> String {
    age.map_or_else(|| "?".to_owned(), |age| age.as_millis().to_string())
}

impl Helper<'_> {
    /// 看一个进程，该拦就拦。
    fn consider(&mut self, pid: i32) {
        let seen_at = Instant::now();
        let Some(first) = Reading::take(pid) else {
            return;
        };
        let copies = copies_dir(self.places);
        match classify(&first.path, &first.args, first.by_system, &copies) {
            Seen::NotOurs => {}
            Seen::Proper { name } => {
                if self.noted.insert((pid, first.started)) {
                    self.log.line(format_args!(
                        "pid {pid}: the copy of {name} started with its data folder argument; leaving it alone (seen {} ms after the process was created)",
                        millis(age_of(pid))
                    ));
                }
            }
            // 第一眼像是没带参数：隔一小会儿再看一遍，两遍一致才算数，“是不是系统启动的”以第二遍为准。
            Seen::Child { .. } | Seen::Stray { .. } => {
                std::thread::sleep(SETTLE);
                let second = Reading::take(pid).filter(|second| second.same_image_as(&first));
                let Some(second) = second else {
                    self.log.line(format_args!(
                        "pid {pid}: two looks at it disagree (it is switching executables, or already gone); leaving it alone this time"
                    ));
                    return;
                };
                match classify(&second.path, &second.args, second.by_system, &copies) {
                    Seen::Stray { name } => self.intercept(pid, &name, seen_at),
                    Seen::Child { name } => {
                        if self.noted.insert((pid, second.started)) {
                            let parent = ffi::pid_parent_and_group(pid)
                                .map_or_else(|| "?".to_owned(), |(parent, _)| parent.to_string());
                            self.log.line(format_args!(
                                "pid {pid}: it runs the main program of {name}'s copy without the argument, but the system did not start it (parent {parent}); leaving it alone"
                            ));
                        }
                    }
                    Seen::NotOurs | Seen::Proper { .. } => {}
                }
            }
        }
    }

    /// 结束一个没带参数就启动的副本，再按平常的流程重开这个 profile。
    ///
    /// 日志里记两个时间。“进程建立后”从系统造出这个进程算起，其中开头一段它还不是 Claude
    /// （系统在检查、装载这个应用）；“看到它之后”从我们头一次看到它已经是 Claude 的程序算起，
    /// 事件及时送到的话，这才是 Claude 自己的代码跑了多久。
    fn intercept(&mut self, pid: i32, name: &str, seen_at: Instant) {
        let started = ffi::pid_start_micros(pid);
        let age = age_of(pid);
        let fresh = age.is_some_and(|age| age < FRESH);
        self.log.line(format_args!(
            "Intercepted pid {pid}: the copy of {name} started without --user-data-dir ({} ms after the process was created, {} ms after we saw it); {}",
            millis(age),
            seen_at.elapsed().as_millis(),
            if fresh {
                "killing it"
            } else {
                "asking it to quit"
            }
        ));
        let gone = if fresh {
            self.kill_outright(pid)
        } else {
            guard::stop(pid, TERM_GRACE, &self.log)
        };
        if !gone {
            self.log
                .line(format_args!("Can't end pid {pid}; not reopening {name}"));
            return;
        }
        self.log.line(format_args!(
            "pid {pid} is gone: {} ms after the process was created, {} ms after we saw it",
            started.map_or_else(
                || "?".to_owned(),
                |started| (procs::now_micros().saturating_sub(started) / 1000).to_string()
            ),
            seen_at.elapsed().as_millis()
        ));
        if manage::existing(self.places, name).is_err() {
            self.log.line(format_args!(
                "There is no profile named {name} (only a copy); not reopening"
            ));
            return;
        }
        if !self.brake.allow(name, Instant::now()) {
            let text = format!(
                "Within {} seconds the copy of {name} started without its arguments {} or more times; this time it is only ended, not reopened",
                REOPEN_WINDOW.as_secs(),
                MAX_REOPENS + 1
            );
            self.log.line(&text);
            Log::alerts(self.places).line(format_args!("{name}: {text}"));
            return;
        }
        match guard::spawn(&self.me, self.places, name, Stdio::null()) {
            Ok(child) => {
                self.log.line(format_args!(
                    "Started a guard (pid {}) to reopen {name} the usual way",
                    child.id()
                ));
                self.guards.push(child);
            }
            Err(e) => self.log.line(format_args!(
                "Can't start a guard; {name} was not reopened: {e}"
            )),
        }
    }

    fn kill_outright(&self, pid: i32) -> bool {
        if let Err(e) = ffi::kill_now(pid) {
            self.log
                .line(format_args!("Sending SIGKILL to pid {pid} failed: {e}"));
        }
        match ffi::wait_for_exit(pid, Some(KILL_WAIT.as_millis() as u64)) {
            Ok(gone) => gone,
            Err(_) => !ffi::pid_alive(pid),
        }
    }

    /// 把进程表里现有的 Claude 主进程都看一遍。
    fn sweep(&mut self) {
        self.noted.retain(|&(pid, _)| ffi::pid_alive(pid));
        for claude in procs::claude_mains() {
            self.consider(claude.pid);
        }
    }

    /// 对每个建好的 profile 做一次事后检查，新出现的问题记下来。
    fn audit(&mut self) {
        for name in manage::names(self.places) {
            let Ok(profile) = Profile::new(&self.places.root, &name) else {
                continue;
            };
            let findings = audit::check(&profile, &self.settings.sources);
            let earlier = self.reported.get(&name).map_or(&[][..], Vec::as_slice);
            let fresh: Vec<Finding> = findings
                .iter()
                .filter(|finding| !earlier.contains(finding))
                .cloned()
                .collect();
            if !fresh.is_empty() {
                for finding in &fresh {
                    self.log.line(format_args!("Alert ({name}): {finding}"));
                }
                let log = Log::for_profile(self.places, &name);
                audit::announce(self.places, &name, &fresh, &log);
            }
            self.reported.insert(name, findings);
        }
    }

    /// 收回已经退出的监护进程。
    fn reap(&mut self) {
        self.guards
            .retain_mut(|child| !matches!(child.try_wait(), Ok(Some(_))));
    }

    /// 下一次最多等多久：到下一次检查、到寿命结束（测试时）、有子进程要收时再短一些。
    fn next_wait(&self, alive: Duration, since_audit: Duration) -> Duration {
        let mut wait = self
            .settings
            .audit_every
            .saturating_sub(since_audit)
            .min(LONGEST_WAIT);
        if let Some(lifetime) = self.settings.lifetime {
            wait = wait.min(lifetime.saturating_sub(alive));
        }
        if !self.guards.is_empty() {
            wait = wait.min(REAP_EVERY);
        }
        // 0 会让 kevent 立刻返回；至少等一小会儿，回到循环开头再判断。
        wait.max(Duration::from_millis(10))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COPIES: &str = "/r/Copies.noindex";

    fn owner(path: &str) -> Option<String> {
        copy_owner(Path::new(path), Path::new(COPIES))
    }

    #[test]
    fn only_the_main_binary_of_a_copy_is_ours() {
        assert_eq!(
            owner("/r/Copies.noindex/工作1.app/Contents/MacOS/Claude").as_deref(),
            Some("工作1")
        );
        assert_eq!(
            owner("/r/Copies.noindex/a b.app/Contents/MacOS/Claude").as_deref(),
            Some("a b")
        );
        for path in [
            // 辅助进程。
            "/r/Copies.noindex/x.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper",
            "/r/Copies.noindex/x.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude",
            // 克隆中途的临时目录。
            "/r/Copies.noindex/.x.new.app/Contents/MacOS/Claude",
            // 别处的 Claude：原版、别的工具的副本、名字相近的目录。
            "/Applications/Claude.app/Contents/MacOS/Claude",
            "/Users/u/Library/Application Support/Other-Tool/Copies.noindex/x.app/Contents/MacOS/Claude",
            "/r/Copies.noindex2/x.app/Contents/MacOS/Claude",
            // 不是应用包、或者不是主程序。
            "/r/Copies.noindex/x/Contents/MacOS/Claude",
            "/r/Copies.noindex/x.app/Contents/MacOS/Other",
            "/r/Copies.noindex/Contents/MacOS/Claude",
        ] {
            assert_eq!(owner(path), None, "{path}");
        }
    }

    fn named(name: &str) -> String {
        name.to_owned()
    }

    #[test]
    fn the_flag_and_who_started_it_decide() {
        let path = Path::new("/r/Copies.noindex/x.app/Contents/MacOS/Claude");
        let copies = Path::new(COPIES);
        let with_flag = [
            "/r/Copies.noindex/x.app/Contents/MacOS/Claude",
            "--user-data-dir=/r/profiles/x/Claude-x",
        ]
        .map(String::from);
        // 带着参数：谁启动的都不管。
        for by_system in [true, false] {
            assert_eq!(
                classify(path, &with_flag, by_system, copies),
                Seen::Proper { name: named("x") }
            );
        }
        // 没带，或者带的是长得像的别的参数。
        for args in [
            vec!["/r/Copies.noindex/x.app/Contents/MacOS/Claude"],
            vec!["Claude", "--user-data-dirs=/a", "--no-sandbox"],
            vec!["Claude", "user-data-dir=/a"],
        ] {
            let args: Vec<String> = args.into_iter().map(String::from).collect();
            // 系统启动的：要拦。
            assert_eq!(
                classify(path, &args, true, copies),
                Seen::Stray { name: named("x") },
                "{args:?}"
            );
            // 某个进程自己起的子进程：不动。
            assert_eq!(
                classify(path, &args, false, copies),
                Seen::Child { name: named("x") },
                "{args:?}"
            );
        }
        // 别处的 Claude 带没带、谁启动的，都不归我们管。
        let elsewhere = Path::new("/Applications/Claude.app/Contents/MacOS/Claude");
        assert_eq!(
            classify(elsewhere, &["Claude".to_owned()], true, copies),
            Seen::NotOurs
        );
    }

    #[test]
    fn two_readings_agree_only_on_the_same_image() {
        let reading = |args: &[&str], started: u64, by_system: bool| Reading {
            path: PathBuf::from("/r/Copies.noindex/x.app/Contents/MacOS/Claude"),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            started: Some(started),
            by_system,
        };
        let first = reading(&["Claude"], 100, false);
        // 进程组晚一步才定下来：还是同一个样子。
        assert!(reading(&["Claude"], 100, true).same_image_as(&first));
        // 换了命令行（重新 exec 过），或者 pid 已经归了另一个进程。
        assert!(!reading(&["Claude", "--user-data-dir=/a"], 100, true).same_image_as(&first));
        assert!(!reading(&["Claude"], 200, true).same_image_as(&first));
    }

    #[test]
    fn a_process_we_cannot_read_might_still_be_from_launchd() {
        // 测试程序自己：读得到，父进程是 cargo，不是 launchd。
        assert!(!maybe_from_launchd(std::process::id() as i32));
        // launchd 自己是 root 的进程，我们读不到它的信息：读不到的一律先跟踪。
        // （刚被 launchd fork 出来、还没换成应用程序的进程就是这种情况。）
        assert!(maybe_from_launchd(LAUNCHD));
    }

    #[test]
    fn a_process_that_is_not_a_claude_has_no_reading() {
        // 测试程序自己：可执行文件不叫 Contents/MacOS/Claude。
        assert_eq!(Reading::take(std::process::id() as i32), None);
        assert_eq!(Reading::take(-1), None);
    }

    #[test]
    fn the_brake_stops_a_reopen_loop() {
        let mut brake = Brake::default();
        let start = Instant::now();
        for i in 0..MAX_REOPENS {
            assert!(brake.allow("x", start + Duration::from_secs(i as u64)));
        }
        assert!(!brake.allow("x", start + Duration::from_secs(10)));
        assert!(!brake.allow("x", start + Duration::from_secs(59)));
        // 别的 profile 不受影响。
        assert!(brake.allow("y", start + Duration::from_secs(10)));
        // 最早的那几次过了时限，就又许了。
        assert!(brake.allow("x", start + REOPEN_WINDOW + Duration::from_secs(1)));
    }

    #[test]
    fn the_wait_is_bounded_by_what_comes_next() {
        let places = Places::new(
            PathBuf::from("/nonexistent/root"),
            PathBuf::from("/nonexistent/Original.app"),
            PathBuf::from("/nonexistent/apps"),
        );
        let mut settings = Settings {
            lifetime: None,
            audit_every: Duration::from_secs(300),
            sources: audit::Sources {
                installer_state: None,
            },
        };
        let helper = |settings: &Settings| -> Duration {
            Helper {
                places: &places,
                settings,
                log: Log::helper(&places),
                me: PathBuf::from("/nonexistent/me"),
                brake: Brake::default(),
                noted: HashSet::new(),
                guards: Vec::new(),
                reported: HashMap::new(),
            }
            .next_wait(Duration::from_secs(10), Duration::from_secs(100))
        };
        assert_eq!(helper(&settings), Duration::from_secs(200));
        settings.lifetime = Some(Duration::from_secs(30));
        assert_eq!(helper(&settings), Duration::from_secs(20));
        settings.lifetime = Some(Duration::from_secs(5));
        assert_eq!(helper(&settings), Duration::from_millis(10));
    }

    #[test]
    fn a_stale_lock_file_does_not_look_like_a_running_helper() {
        let dir = crate::testdir::TestDir::new("helper-running");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        assert_eq!(running(&places), None);
        // 文件里写的是这个测试进程自己的 pid：它活着，但它不是后台助手。
        std::fs::write(lock_path(&places), format!("{}\n", std::process::id())).expect("写锁文件");
        assert_eq!(running(&places), None);
        std::fs::write(lock_path(&places), "不是数字").expect("写锁文件");
        assert_eq!(running(&places), None);
    }

    #[test]
    fn the_lock_records_who_holds_it() {
        let dir = crate::testdir::TestDir::new("helper-lock");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        let lock = take_lock(&places).expect("拿锁出错").expect("应该拿得到");
        let text = std::fs::read_to_string(lock_path(&places)).expect("读锁文件");
        assert_eq!(text.trim(), std::process::id().to_string());
        drop(lock);
    }

    #[test]
    fn nothing_of_ours_is_running_in_an_empty_root() {
        let dir = crate::testdir::TestDir::new("helper-strays");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        // 机器上别处的 Claude（原版、别的工具的副本）不在这个根目录下面，一个都不算。
        assert_eq!(strays(&places), []);
    }
}
