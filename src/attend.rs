//! 监护进程在 Claude 活着的这段时间里做的事：等它退出；带着界面进程（边框、菜单栏项）；
//! Claude 自己重启了就跟过去接着看。
//!
//! 这里和 `guard` 一样不建窗口，这个程序里根本没有 AppKit。界面在另一个程序（`claude-profiles-ui`）起的
//! 另一个进程里，这里只管起它、看着它、收它：
//!
//! - 界面进程意外退出：隔一会儿重起，一次监护里最多重起几次。
//! - 界面进程因为“自己的窗口太多”退出（退出码 75）：边框从此停用，记一条告警；
//!   菜单栏项开着的话再起一个不画边框的，好让人在菜单里看到这件事。
//! - Claude 退出了，界面进程自己会跟着走；不走就结束它。
//!
//! Claude 的“应用内重启”：Electron 先起一个带 `--type=relauncher` 的辅助进程，它等老的主进程退出，
//! 再把新的拉起来。所以老的主进程一退出，就看一眼有没有重启助手或者已经起来的新实例：
//! 有就接着监护新的，没有就是普通的退出。
//!
//! 按 Claude 自己的代码，重启时原来的命令行参数（包括 `--user-data-dir`）会原样带给新实例
//! （读代码得出的，没有在真 Claude 上触发过一次重启来看）。
//! 万一没带，新实例用的就不是这个 profile 的数据目录：不跟它，监护到此为止。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::claim::{self, Claimed};
use crate::ffi;
use crate::log::Log;
use crate::look;
use crate::procs;
use crate::profile::{self, Places, Profile};
use crate::router;
use crate::tools;

/// 设成 `off` 就不起界面进程。测试和排查问题用。
pub const ENV_UI: &str = "CLAUDE_PROFILES_UI";
/// 界面进程因为自己的窗口太多而退出时用的退出码。和 `ui::overlay` 里的是同一个数。
pub const EXIT_TOO_MANY_WINDOWS: i32 = 75;
/// 告诉界面进程“这次不许画边框”的参数。
pub const BORDERS_OFF_FLAG: &str = "--borders-off";

/// 一次监护里，界面进程意外退出后最多重起这么多次。
const UI_RESTARTS: u32 = 3;
/// 界面进程退出之后隔多久重起。
const UI_RESTART_DELAY: Duration = Duration::from_secs(2);
/// 没有界面进程的时候，隔多久看一眼外观设置（也许刚被打开）。
const LOOK_POLL: Duration = Duration::from_secs(3);
/// Claude 退出之后，等界面进程自己走，最多等这么久，然后结束它。
const UI_FAREWELL: Duration = Duration::from_millis(400);
/// 老的主进程退出后，隔这些毫秒各看一眼有没有重启的迹象。都没有就是普通的退出。
/// 看不止一眼，是因为看进程表不是一瞬间的事，重启助手正好在这一瞬间换成新实例时会漏看。
const RELAUNCH_GLANCES_MS: [u64; 3] = [0, 60, 140];
/// 看到重启的迹象之后，等新实例出现的时限。
const RELAUNCH_LIMIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(50);
/// Claude 起来之后隔这些秒各看一次链接还在不在路由手里（Claude 启动时会把它设回自己），不在就拿回来。
/// 看几次是因为不知道它具体哪一刻去设；之后就不再看了，不常驻地盯着。
const RECLAIM_AFTER_SECS: [u64; 3] = [8, 30, 120];
/// 测试用：换一组秒数，逗号隔开。
pub const ENV_RECLAIM_SECS: &str = "CLAUDE_PROFILES_RECLAIM_SECS";

/// 界面进程用的那份可执行文件放在哪：`<root>/ui/<名字>`。
pub fn ui_program_path(places: &Places, profile: &Profile) -> PathBuf {
    places.root.join("ui").join(profile.name())
}

/// 界面进程的状态。
enum Ui {
    /// 没起。外观设置里有东西要显示了就起。
    Idle,
    Running {
        child: Child,
        borders: bool,
    },
    /// 退出了，到点再起。
    Retry {
        at: Instant,
        borders: bool,
    },
    /// 这次监护里不再起了。
    Off,
}

pub struct Attendant<'a> {
    pub places: &'a Places,
    pub profile: &'a Profile,
    pub log: &'a Log,
}

impl Attendant<'_> {
    /// 一直等到这个 profile 的 Claude 真的没了（它自己重启的话就跟过去）才返回。
    /// 返回最后看着的那个 pid。
    pub fn attend(&self, first: i32) -> i32 {
        let mut pid = first;
        // 这两样跟着这一次监护走，Claude 自己重启也不清零：停用了的边框不会因此回来，
        // 界面进程一共能重起几次也不会因此多出来。
        let mut borders = true;
        let mut restarts = 0;
        loop {
            self.watch(pid, &mut borders, &mut restarts);
            match self.successor() {
                Some(next) => {
                    self.log.line(format_args!(
                        "Claude restarted itself (pid {pid} → {next}); still guarding"
                    ));
                    pid = next;
                }
                None => return pid,
            }
        }
    }

    fn ui_enabled() -> bool {
        !std::env::var(ENV_UI).is_ok_and(|value| value == "off")
    }

    /// 等 `claude` 退出，期间带着界面进程。
    fn watch(&self, claude: i32, borders: &mut bool, restarts: &mut u32) {
        let mut ui = if !Self::ui_enabled() || *restarts > UI_RESTARTS {
            Ui::Off
        } else {
            Ui::Idle
        };
        let mut deaf = false;
        let started = Instant::now();
        let mut reclaims = Self::reclaim_times().into_iter().peekable();
        while ffi::pid_alive(claude) {
            if reclaims
                .peek()
                .is_some_and(|after| started.elapsed() >= *after)
            {
                reclaims.next();
                self.reclaim_links();
            }
            ui = match ui {
                Ui::Idle if Self::worth_starting(&look::load(self.profile), *borders) => {
                    self.start_ui(claude, *borders)
                }
                Ui::Retry { at, borders } if Instant::now() >= at => self.start_ui(claude, borders),
                other => other,
            };
            let mut pids = vec![claude];
            let timeout = match &ui {
                Ui::Running { child, .. } => {
                    pids.push(child.id() as i32);
                    None
                }
                Ui::Idle => Some(LOOK_POLL),
                Ui::Retry { at, .. } => {
                    Some(at.saturating_duration_since(Instant::now()) + Duration::from_millis(10))
                }
                Ui::Off => None,
            };
            // 下一次“看链接还在不在手里”的时刻也要醒。
            let until_reclaim = reclaims
                .peek()
                .map(|after| after.saturating_sub(started.elapsed()) + Duration::from_millis(10));
            let timeout = match (timeout, until_reclaim) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            match ffi::wait_for_any_exit(&pids, timeout.map(|limit| limit.as_millis() as u64)) {
                Ok(Some(pid)) if pid == claude => break,
                Ok(Some(_)) => ui = self.ui_ended(ui, borders, restarts),
                Ok(None) => {}
                // 我们起的 Claude 是自己的进程，问它不会“没有权限”。出了这个错，说明这个 pid 已经是
                // 别的用户的另一个进程了：Claude 早就退出了。
                Err(e) if e.raw_os_error() == Some(libc::EPERM) => {
                    self.log.line(format_args!(
                        "pid {claude} now belongs to another user; treating Claude as exited"
                    ));
                    break;
                }
                Err(e) => {
                    // 只记一次：这条路上每秒转一圈，不能每圈一行。
                    if !deaf {
                        deaf = true;
                        self.log.line(format_args!(
                            "Can't wait for the exit of pid {claude} ({e}); checking once a second instead"
                        ));
                    }
                    // 退出事件收不到，界面进程走没走就自己问。
                    let gone = match &mut ui {
                        Ui::Running { child, .. } => !matches!(child.try_wait(), Ok(None)),
                        _ => false,
                    };
                    if gone {
                        ui = self.ui_ended(ui, borders, restarts);
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        }
        self.dismiss(ui);
    }

    fn reclaim_times() -> Vec<Duration> {
        let custom = std::env::var(ENV_RECLAIM_SECS).ok().map(|text| {
            text.split(',')
                .filter_map(|secs| secs.trim().parse().ok())
                .collect::<Vec<u64>>()
        });
        let mut secs = custom.unwrap_or_else(|| RECLAIM_AFTER_SECS.to_vec());
        secs.sort_unstable();
        secs.into_iter().map(Duration::from_secs).collect()
    }

    /// 装了链接路由的话，看链接还在不在它手里，不在就拿回来。没装就什么都不做。
    fn reclaim_links(&self) {
        let Some(conf) = router::installed(self.places) else {
            return;
        };
        let scheme = &conf.scheme;
        match claim::claim(scheme, &router::path(self.places)) {
            Ok(Claimed::Kept) => {}
            Ok(Claimed::Took(before)) => self.log.line(format_args!(
                "{scheme}:// links taken back for the router (they were with {})",
                before.map_or_else(|| "no app".to_owned(), |app| app.display().to_string())
            )),
            Err(e) => self.log.line(format_args!(
                "Couldn't take the {scheme}:// links back for the router: {e}"
            )),
        }
    }

    /// 现在起界面进程有没有东西可显示。边框停用之后只剩菜单栏项。
    fn worth_starting(look: &look::Look, borders: bool) -> bool {
        look.menu || (borders && look.wants_anything())
    }

    /// 界面进程用的可执行文件：把旁边的界面程序复制一份到 `<root>/ui/<名字>`。
    ///
    /// 不直接从原处起，是因为从 Dock 启动时它在包装应用里面：界面进程要是从那里起，
    /// 系统会把它当成“包装应用正在运行”，之后再点 Dock 图标就只是把它激活，不再经过监护进程。
    /// 复制出来的这份不在任何应用包里，名字就是 profile 的名字，活动监视器里一眼认得出。
    fn ui_program(&self) -> Result<PathBuf, String> {
        let source = tools::ui_program()?;
        let program = ui_program_path(self.places, self.profile);
        if let Some(dir) = program.parent() {
            tools::private_dir(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
        }
        // 先删再复制：换一个新文件，不去改写可能还在被执行的旧文件。
        let _ = std::fs::remove_file(&program);
        std::fs::copy(&source, &program)
            .map_err(|e| format!("Can't copy {}: {e}", program.display()))?;
        Ok(program)
    }

    fn start_ui(&self, claude: i32, borders: bool) -> Ui {
        let spawned = self.ui_program().and_then(|program| {
            // 标准错误接到这个 profile 的日志，万一它 panic，话不会丢。
            let stderr = self.log.open().map_or_else(|_| Stdio::null(), Stdio::from);
            let mut command = Command::new(&program);
            command
                .arg("ui")
                .arg(self.profile.name())
                .arg(claude.to_string());
            if !borders {
                command.arg(BORDERS_OFF_FLAG);
            }
            command
                .env(profile::ENV_ROOT, &self.places.root)
                .env(profile::ENV_ORIGINAL, &self.places.original)
                .env(profile::ENV_APPS, &self.places.apps)
                // 它的标准输入是一根管道，另一头在我们手里：我们把这头关掉（或者我们自己没了），
                // 它那边就知道该收工了。
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(stderr)
                .spawn()
                .map_err(|e| format!("Can't start {}: {e}", program.display()))
        });
        match spawned {
            Ok(child) => {
                self.log.line(format_args!(
                    "Spawned the UI process (pid {}){}",
                    child.id(),
                    if borders { "" } else { ", window borders off" }
                ));
                Ui::Running { child, borders }
            }
            Err(why) => {
                self.log.line(format_args!(
                    "The UI process did not start: {why}. This run has no window border or menu bar item"
                ));
                Ui::Off
            }
        }
    }

    /// 界面进程退出了：收回它，决定之后怎么办。
    fn ui_ended(&self, ui: Ui, allowed: &mut bool, restarts: &mut u32) -> Ui {
        let Ui::Running { mut child, borders } = ui else {
            return ui;
        };
        let pid = child.id();
        let code = child.wait().ok().and_then(|status| status.code());
        match code {
            // 它自己说该走了（到了测试给的时限之类）：不再起。
            Some(0) => {
                self.log
                    .line(format_args!("The UI process (pid {pid}) exited on its own"));
                Ui::Off
            }
            Some(EXIT_TOO_MANY_WINDOWS) if borders => {
                let text = format!(
                    "{}: the UI process went over its window limit, so the window border is off (it comes back when this profile is reopened)",
                    self.profile.name()
                );
                self.log.line(&text);
                Log::alerts(self.places).line(&text);
                *allowed = false;
                if look::load(self.profile).menu {
                    Ui::Retry {
                        at: Instant::now() + UI_RESTART_DELAY,
                        borders: false,
                    }
                } else {
                    // 现在没有东西可显示；之后把菜单栏项打开的话再起（不画边框）。
                    Ui::Idle
                }
            }
            other => {
                *restarts += 1;
                let how = other.map_or_else(
                    || "killed by a signal".to_owned(),
                    |code| format!("exit code {code}"),
                );
                if *restarts > UI_RESTARTS {
                    self.log.line(format_args!(
                        "The UI process (pid {pid}) exited unexpectedly again ({how}); it has been restarted {UI_RESTARTS} times already and will not be started again this run"
                    ));
                    Ui::Off
                } else {
                    self.log.line(format_args!(
                        "The UI process (pid {pid}) exited unexpectedly ({how}); restarting in {} seconds (attempt {restarts})",
                        UI_RESTART_DELAY.as_secs()
                    ));
                    Ui::Retry {
                        at: Instant::now() + UI_RESTART_DELAY,
                        borders,
                    }
                }
            }
        }
    }

    /// Claude 已经退出：叫界面进程收工，等一小会儿；不走就结束它。总之要收回来，不留僵尸进程。
    fn dismiss(&self, ui: Ui) {
        let Ui::Running { mut child, .. } = ui else {
            return;
        };
        // 关掉管道的这一头，它那边马上知道。
        drop(child.stdin.take());
        let begun = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if begun.elapsed() < UI_FAREWELL => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => break,
            }
        }
        self.log.line(format_args!(
            "The UI process (pid {}) did not exit on its own; ending it",
            child.id()
        ));
        let _ = child.kill();
        let _ = child.wait();
    }

    /// 老的主进程刚退出：它是不是在自己重启？是的话等新的出现，返回新的 pid。
    fn successor(&self) -> Option<i32> {
        let data_dir = self.profile.data_dir();
        let copy = self.profile.copy_path();
        let mut relaunching = false;
        for pause in RELAUNCH_GLANCES_MS {
            std::thread::sleep(Duration::from_millis(pause));
            if let Some(found) = self.look_for_successor(&copy, &data_dir) {
                return found;
            }
            if procs::relauncher_in(&copy).is_some() {
                relaunching = true;
                break;
            }
        }
        if !relaunching {
            return None;
        }
        self.log
            .line("Claude is restarting itself; waiting for the new instance");
        let begun = Instant::now();
        while begun.elapsed() < RELAUNCH_LIMIT {
            if let Some(found) = self.look_for_successor(&copy, &data_dir) {
                return found;
            }
            std::thread::sleep(POLL);
        }
        self.log.line(format_args!(
            "Waited {} seconds; the restarted instance never appeared",
            RELAUNCH_LIMIT.as_secs()
        ));
        None
    }

    /// 看一眼进程表。`Some(Some(pid))`：有带着我们数据目录的新实例，跟它。
    /// `Some(None)`：这个副本有实例在跑，但没带我们的数据目录参数——那不是这个 profile，不跟，监护到此为止
    /// （不带参数启动的副本归后台助手拦，事后检查也会报）。`None`：还什么都没看到。
    ///
    /// 第二种情况不靠“看见重启助手”来认：助手把新的拉起来就退出了，前后只有几毫秒，多半看不见。
    fn look_for_successor(&self, copy: &Path, data_dir: &Path) -> Option<Option<i32>> {
        if let Some(pid) = procs::running_with_data_dir(data_dir) {
            return Some(Some(pid));
        }
        let stray = stray_main(copy, data_dir)?;
        self.log.line(format_args!(
            "An instance of this copy is running (pid {stray}) without this profile's data folder argument: most likely Claude dropped the argument when it restarted itself. Not following it; the guard stops here"
        ));
        Some(None)
    }
}

/// 这个副本的主进程里，没在用这个数据目录的那一个。
fn stray_main(copy: &Path, data_dir: &Path) -> Option<i32> {
    procs::claude_mains()
        .into_iter()
        .find(|claude| claude.path.starts_with(copy) && !claude.uses(data_dir))
        .map(|claude| claude.pid)
}
