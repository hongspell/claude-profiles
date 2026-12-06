//! 监护进程：一个 profile 的一次启动，从拿锁到 Claude 退出。
//!
//! 顺序：拿这个 profile 的锁 → 看现状 →
//! 已在运行就只切到前台 → 否则按版本决定要不要先重新克隆副本 → 启动 → 确认数据目录真的生效 → 等它退出。
//!
//! 这里不建任何窗口，也不调用 AppKit：监护进程自己的窗口数必须是 0。
//! 边框和菜单栏项在另一个进程里（`ui`），由 `attend` 起它、看着它。

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::attend::Attendant;
use crate::audit;
use crate::bundle::Bundle;
use crate::copy::{self, CloneError};
use crate::ffi;
use crate::launch::{self, Decision, Refusal};
use crate::log::Log;
use crate::look;
use crate::policy::{self, Ensured};
use crate::procs::{self, ClaudeMain};
use crate::profile::{self, NameError, Places, Profile};
use crate::tools;

pub const ENV_CONFIRM_SECS: &str = "CLAUDE_PROFILES_CONFIRM_SECS";
pub const ENV_DEFAULT_DATA: &str = "CLAUDE_PROFILES_DEFAULT_DATA";

/// 锁被别的监护进程拿着、而 Claude 又还没出现时，最多等这么久（那边可能正在克隆副本）。
const BUSY_LIMIT: Duration = Duration::from_secs(60);
/// 请求启动之后，带着我们参数的主进程最晚这么久要出现在进程表里。
const APPEAR_LIMIT: Duration = Duration::from_secs(10);
/// 启动后确认数据目录生效的默认时限。
const CONFIRM_LIMIT: Duration = Duration::from_secs(15);
/// 请它退出之后等多久再强杀。实测刚启动的 Claude 收到 SIGTERM 后 0.9 秒内退出。
const TERM_GRACE: Duration = Duration::from_secs(3);
const KILL_WAIT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);
const CONFIRM_POLL: Duration = Duration::from_millis(100);
/// 切到前台之后隔这么久再看一眼它是不是还活着。
const SETTLE: Duration = Duration::from_millis(300);
/// “看现状 → 发现在运行 → 去激活 → 它却正好退出”最多重来这么多轮。
const ROUNDS: u32 = 3;
/// 连续这么多次都看到它开着默认数据目录里的文件，才认定参数没生效。
/// 一直开着的文件（数据库的锁之类）每次都在；偶尔读一下就关的文件不会连续撞上。
const WRONG_DIR_STRIKES: u32 = 3;

/// 可以调的东西。平时都用默认值，测试时用环境变量改。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// 启动后多久之内必须看到它打开了数据目录里的文件。
    pub confirm_limit: Duration,
    /// 不带参数的 Claude 用的数据目录。我们启动的实例开着这里面的文件，就说明参数没有生效。
    pub default_data_dir: Option<PathBuf>,
    /// 事后检查去哪里找事实。
    pub audit: audit::Sources,
}

impl Settings {
    pub fn from_env() -> Result<Self, String> {
        let confirm_limit = std::env::var(ENV_CONFIRM_SECS)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .filter(|&secs| secs > 0)
            .map_or(CONFIRM_LIMIT, Duration::from_secs);
        let default_data_dir = match profile::env_path(ENV_DEFAULT_DATA)? {
            Some(dir) => Some(dir),
            None => profile::env_path("HOME")?
                .map(|home| home.join("Library/Application Support/Claude")),
        };
        Ok(Self {
            confirm_limit,
            // 系统报上来的打开文件路径是真实路径，这里也要用真实路径才比得上。
            default_data_dir: default_data_dir
                .map(|dir| std::fs::canonicalize(&dir).unwrap_or(dir)),
            audit: audit::Sources::from_env()?,
        })
    }
}

/// 这次启动的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// 它已在运行，有别的监护进程看着：只把它切到前台。
    Activated { pid: i32 },
    /// 它已在运行，但没有监护进程看着：切到前台，并由我们接着看。
    Adopted { pid: i32 },
    /// 新启动了一个，并且确认了数据目录生效。两个用时都从请求启动那一刻算起。
    Launched {
        pid: i32,
        version: Bundle,
        appeared: Duration,
        confirmed: Duration,
    },
}

impl Started {
    pub fn pid(&self) -> i32 {
        match self {
            Self::Activated { pid } | Self::Adopted { pid } | Self::Launched { pid, .. } => *pid,
        }
    }
}

impl fmt::Display for Started {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Activated { pid } => {
                write!(f, "Already running (pid {pid}); brought to the front")
            }
            Self::Adopted { pid } => write!(
                f,
                "Already running (pid {pid}) without a guard; brought to the front and now guarded"
            ),
            Self::Launched {
                pid,
                version,
                appeared,
                confirmed,
            } => write!(
                f,
                "Started (pid {pid}, copy {version}); process appeared in {} ms, data folder confirmed in {} ms",
                appeared.as_millis(),
                confirmed.as_millis()
            ),
        }
    }
}

/// 没能启动的原因。
#[derive(Debug)]
pub enum Failure {
    BadName(NameError),
    ProfileDir(io::Error),
    Lock(io::Error),
    /// 别的监护进程一直拿着锁，Claude 却一直没出现。
    Busy(Duration),
    Refused(Refusal),
    Clone(CloneError),
    /// 数据目录在默认数据目录里面，没法分辨参数生没生效。
    DataDirInsideDefault(PathBuf),
    Policy(io::Error),
    DataDir(io::Error),
    Open(String),
    Activate(String),
    /// 启动了，但进程表里一直没有带着我们参数的主进程。
    NeverAppeared(Duration),
    /// 它起来了，命令行里却没有我们的数据目录（已结束它）。
    ArgsDropped(i32),
    /// 还没确认它就退出了。
    ExitedEarly,
    /// 它开着默认数据目录里的文件（已结束它）。
    WrongDataDir(PathBuf),
    /// 限时内没看到它打开数据目录里的文件（已结束它）。
    Unconfirmed(Duration),
    /// 每次去激活它都正好退出，一连几轮都是这样。
    Unsettled,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadName(e) => write!(f, "The name can't be used: {e}"),
            Self::ProfileDir(e) => write!(f, "Can't create this profile's folder: {e}"),
            Self::Lock(e) => write!(f, "Can't take this profile's lock: {e}"),
            Self::Busy(limit) => write!(
                f,
                "Another launch is holding this profile, and Claude did not appear within {} seconds",
                limit.as_secs()
            ),
            Self::Refused(why) => write!(f, "{why}"),
            Self::Clone(e) => write!(
                f,
                "Cloning the copy failed, and there is no usable older copy: {e}"
            ),
            Self::DataDirInsideDefault(dir) => write!(
                f,
                "The data folder can't be inside Claude's default data folder ({})",
                dir.display()
            ),
            Self::Policy(e) => write!(
                f,
                "Can't write the policy that blocks auto-update, so not starting: {e}"
            ),
            Self::DataDir(e) => write!(f, "Can't create the data folder: {e}"),
            Self::Open(why) => write!(f, "Can't start the copy: {why}"),
            Self::Activate(why) => write!(f, "It is running, but switching to it failed: {why}"),
            Self::NeverAppeared(limit) => write!(
                f,
                "No Claude main process carrying our data folder argument appeared within {} seconds of the launch request",
                limit.as_secs()
            ),
            Self::ArgsDropped(pid) => write!(
                f,
                "Claude came up (pid {pid}) without --user-data-dir on its command line; ended it"
            ),
            Self::ExitedEarly => write!(f, "Claude exited before the data folder was confirmed"),
            Self::WrongDataDir(path) => write!(
                f,
                "This version of Claude no longer accepts --user-data-dir: it has {} open in the default data folder; ended it",
                path.display()
            ),
            Self::Unsettled => write!(
                f,
                "Claude on this data folder exited {ROUNDS} times in a row just as we went to activate it; not starting for now"
            ),
            Self::Unconfirmed(limit) => write!(
                f,
                "Claude did not open any file in the data folder within {} seconds of starting, so --user-data-dir can't be confirmed; ended it",
                limit.as_secs()
            ),
        }
    }
}

/// 监护进程的全过程。启动阶段一有结果就交给 `announce`（只交一次），之后如果由我们监护，一直等到 Claude 退出才返回。
///
/// 事后检查发现的问题在启动之前逐条交给 `warn`（同时也记进日志）。
pub fn run(
    places: &Places,
    name: &str,
    settings: &Settings,
    warn: &dyn Fn(&audit::Finding),
    announce: impl FnOnce(&Result<Started, Failure>),
) -> bool {
    let log = Log::for_profile(places, name);
    let (result, lock) = match begin(places, name, settings, warn, &log) {
        Ok((started, lock)) => (Ok(started), lock),
        Err(failure) => (Err(failure), None),
    };
    match &result {
        Ok(started) => log.line(started),
        Err(failure) => log.line(format_args!("Did not start: {failure}")),
    }
    announce(&result);
    if let (Ok(started), Some(lock)) = (&result, lock) {
        let pid = started.pid();
        // 启动时的问题已经在拿到锁之后报过了；这里记下现状，退出时只报新出现的。
        let profile = Profile::new(&places.root, name).ok();
        let check = || {
            profile
                .as_ref()
                .map(|profile| audit::check(profile, &settings.audit))
                .unwrap_or_default()
        };
        let before = check();
        // 等它退出。期间带着界面进程（另一个进程，这里仍然不建窗口）；它自己重启了就跟过去。
        let last = match &profile {
            Some(profile) => Attendant {
                places,
                profile,
                log: &log,
            }
            .attend(pid),
            None => {
                watch(pid, &log);
                pid
            }
        };
        // Claude 准备安装更新时留下的标记，下次启动它自己就删掉了，所以要趁它刚退出的时候看。
        let fresh = audit::new_at_exit(&before, check());
        audit::announce(places, name, &fresh, &log);
        // 锁一直拿到这里：Claude 活着的时候，别的监护进程拿不到锁，只会去激活它。
        drop(lock);
        log.line(format_args!("Claude (pid {last}) exited; guard finished"));
    }
    result.is_ok()
}

/// 另起一个监护进程。它自己脱离我们的会话，我们退出后它接着跑。
pub fn spawn(me: &Path, places: &Places, name: &str, stdout: Stdio) -> io::Result<Child> {
    // 监护进程的标准错误接到这个 profile 的日志，万一它 panic，话不会丢。
    let stderr = Log::for_profile(places, name)
        .open()
        .map_or_else(|_| Stdio::null(), Stdio::from);
    Command::new(me)
        .arg("guard")
        .arg(name)
        // 位置明着传过去：从包装应用启动时环境里没有这些，各条路进来的监护进程要看到同一组位置。
        .env(profile::ENV_ROOT, &places.root)
        .env(profile::ENV_ORIGINAL, &places.original)
        .env(profile::ENV_APPS, &places.apps)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
}

/// 启动阶段。返回的锁是 `Some` 表示这个 profile 归我们监护。
fn begin(
    places: &Places,
    name: &str,
    settings: &Settings,
    warn: &dyn Fn(&audit::Finding),
    log: &Log,
) -> Result<(Started, Option<File>), Failure> {
    let profile = Profile::new(&places.root, name).map_err(Failure::BadName)?;
    tools::private_dir(&profile.dir()).map_err(Failure::ProfileDir)?;
    let data_dir = profile.data_dir();
    let begun = Instant::now();
    let mut wait_for_lock = false;
    loop {
        if let Some(lock) = tools::try_lock(&profile.lock_path()).map_err(Failure::Lock)? {
            let started = guarded(places, &profile, settings, warn, log)?;
            return Ok((started, Some(lock)));
        }
        // 别的监护进程拿着锁：它要么正看着一个运行中的 Claude，要么正在启动。
        if !wait_for_lock && let Some(pid) = procs::running_with_data_dir(&data_dir) {
            let activated = activate(pid, &data_dir);
            std::thread::sleep(SETTLE);
            if ffi::pid_alive(pid) {
                // 它还在：切过去了就完事，切不过去就照实说。
                return activated.map(|()| (Started::Activated { pid }, None));
            }
            // 它偏偏在这一刻退出了（常见的是刚退出又马上点开）。上面那次 open 可能落空，
            // 也可能已经带着参数起了一个新的：等那边放开锁，拿到锁之后重新看现状再决定。
            log.line(format_args!(
                "pid {pid} exited just now; starting over once the lock is released"
            ));
            wait_for_lock = true;
        }
        if begun.elapsed() >= BUSY_LIMIT {
            return Err(Failure::Busy(BUSY_LIMIT));
        }
        std::thread::sleep(POLL);
    }
}

/// 拿着锁之后做的事。
fn guarded(
    places: &Places,
    profile: &Profile,
    settings: &Settings,
    warn: &dyn Fn(&audit::Finding),
    log: &Log,
) -> Result<Started, Failure> {
    // 事后检查：关闭自更新有没有失效。只报告，不拦着启动——启动决策本来就不降级、不乱动副本。
    let findings = audit::check(profile, &settings.audit);
    audit::announce(places, profile.name(), &findings, log);
    findings.iter().for_each(warn);
    for _ in 0..ROUNDS {
        let seen = launch::observe(profile, &places.original);
        let decision = launch::decide(&seen);
        log.line(format_args!(
            "Copy {}, original {}: {decision}",
            seen.copy, seen.original
        ));
        match decision {
            Decision::Activate(pid) => {
                // 我们拿到了锁，说明没有监护进程在看着它（上一个被结束了，或者它是从别的途径起来的）。
                let data_dir = profile.data_dir();
                let activated = activate(pid, &data_dir);
                std::thread::sleep(SETTLE);
                if ffi::pid_alive(pid) {
                    // 没人看着它，也就不知道有没有人验证过它：接手之前照样确认数据目录生效，
                    // 不生效同样结束它。验证排在“切没切过去”前面，因为用错数据目录比切不到前台要紧。
                    match confirm(pid, &data_dir, settings, Instant::now(), log) {
                        Ok(_) => {
                            activated?;
                            return Ok(Started::Adopted { pid });
                        }
                        // 验证的当口它退出了：和下面一样处理。
                        Err(Failure::ExitedEarly) => {}
                        Err(failure) => return Err(failure),
                    }
                }
                // 它正好退出了：现状变了，重新看一遍再决定。
                log.line(format_args!("pid {pid} exited just now; looking again"));
            }
            Decision::Refuse(why) => return Err(Failure::Refused(why)),
            Decision::Launch => {
                if let Some(version) = audit::adopt_baseline(profile) {
                    log.line(format_args!(
                        "This copy has no clone record; taking its current version {version} as the baseline"
                    ));
                }
                dress(places, profile, log);
                return start(profile, settings, log);
            }
            Decision::CloneThenLaunch => {
                reclone(places, profile, log)?;
                dress(places, profile, log);
                return start(profile, settings, log);
            }
        }
    }
    Err(Failure::Unsettled)
}

fn reclone(places: &Places, profile: &Profile, log: &Log) -> Result<(), Failure> {
    let copy = profile.copy_path();
    let begun = Instant::now();
    match copy::refresh(&places.original, &copy, &tools::verify_signature) {
        Ok(version) => {
            log.line(format_args!(
                "Cloned the copy from the original, version {version}, in {} ms",
                begun.elapsed().as_millis()
            ));
            if let Err(e) = audit::record_clone(profile, &version) {
                log.line(format_args!("Can't record the cloned version: {e}"));
            }
            Ok(())
        }
        // 克隆不成而原来的副本还能用，这次就先用它，下次启动再试。
        Err(e) => match Bundle::read(&copy) {
            Bundle::Present(version) => {
                log.line(format_args!(
                    "Cloning again failed ({e}); using the existing copy this time (version {version})"
                ));
                Ok(())
            }
            _ => Err(Failure::Clone(e)),
        },
    }
}

/// 给副本设图标最多等多久。
const DRESS_LIMIT: Duration = Duration::from_secs(10);

/// 副本的自定义图标放在包最外层的这个文件里（名字末尾是一个回车符，系统定的）。
const ICON_FILE: &str = "Icon\r";

/// 启动之前让副本带上这个 profile 颜色的图标（原版图标右下角一个圆点），程序坞和 Cmd-Tab 里才分得出谁是谁。
///
/// 画图要 AppKit，这个程序里没有，所以叫旁边的界面程序去做。副本是新克隆的、或者颜色换过了才做；
/// 做不成只记一笔，不拦着启动。包里 `Contents` 下面的东西不动，签名还在。
fn dress(places: &Places, profile: &Profile, log: &Log) {
    let color = look::load(profile).color;
    let wanted = format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b);
    let copy = profile.copy_path();
    let record = profile.dir().join("icon");
    let current = std::fs::read_to_string(&record).unwrap_or_default();
    if current.trim() == wanted && copy.join(ICON_FILE).exists() {
        return;
    }
    let done = tools::ui_program().and_then(|program| {
        let mut child = Command::new(program)
            .arg("icon")
            .arg(&copy)
            .arg(&places.original)
            .arg(&wanted)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("can't start the UI program: {e}"))?;
        let begun = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(status)) => return Err(format!("the UI program failed ({status})")),
                Ok(None) if begun.elapsed() < DRESS_LIMIT => std::thread::sleep(POLL),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("it took too long".to_owned());
                }
                Err(e) => return Err(format!("can't wait for the UI program: {e}")),
            }
        }
    });
    match done {
        Ok(()) => {
            if let Err(e) = std::fs::write(&record, &wanted) {
                log.line(format_args!("Can't record the copy's icon color: {e}"));
            }
            log.line(format_args!("Gave the copy an icon with a {wanted} dot"));
        }
        Err(e) => log.line(format_args!("The copy keeps the plain icon: {e}")),
    }
}

/// 启动副本并验证。
fn start(profile: &Profile, settings: &Settings, log: &Log) -> Result<Started, Failure> {
    let copy = profile.copy_path();
    let data_dir = profile.data_dir();
    if let Some(default_dir) = &settings.default_data_dir
        && data_dir.starts_with(default_dir)
    {
        return Err(Failure::DataDirInsideDefault(default_dir.clone()));
    }
    // 副本不许自更新。保证不了这一点就不启动。
    if policy::ensure(&profile.policy_dir()).map_err(Failure::Policy)? == Ensured::Written {
        log.line("The policy that blocks auto-update was missing or changed; rewrote it");
    }
    tools::private_dir(&data_dir).map_err(Failure::DataDir)?;

    let version = Bundle::read(&copy);
    let since = procs::now_micros();
    let requested = Instant::now();
    tools::open_new_instance(&copy, &[data_dir_flag(&data_dir)]).map_err(Failure::Open)?;
    let pid = appear(&copy, &data_dir, since, log)?;
    let appeared = requested.elapsed();
    let confirmed = confirm(pid, &data_dir, settings, requested, log)?;
    Ok(Started::Launched {
        pid,
        version,
        appeared,
        confirmed,
    })
}

fn data_dir_flag(data_dir: &Path) -> OsString {
    let mut flag = OsString::from(procs::USER_DATA_DIR_FLAG);
    flag.push(data_dir);
    flag
}

/// 验证的第一步：找到我们刚启动的主进程——从这个副本运行、命令行带着我们的数据目录。
fn appear(copy: &Path, data_dir: &Path, since: u64, log: &Log) -> Result<i32, Failure> {
    let begun = Instant::now();
    loop {
        let from_copy: Vec<ClaudeMain> = procs::claude_mains()
            .into_iter()
            .filter(|claude| claude.path.starts_with(copy))
            .collect();
        // 先找带着我们参数的：它在，就不管旁边有没有别的（那种归后台助手管）。
        if let Some(claude) = from_copy.iter().find(|claude| claude.uses(data_dir)) {
            return Ok(claude.pid);
        }
        if let Some(claude) = from_copy
            .iter()
            .find(|claude| lost_its_arguments(claude, since))
        {
            log.line(format_args!(
                "pid {} came up from the copy without the data folder on its command line; ending it",
                claude.pid
            ));
            stop(claude.pid, TERM_GRACE, log);
            return Err(Failure::ArgsDropped(claude.pid));
        }
        if begun.elapsed() >= APPEAR_LIMIT {
            return Err(Failure::NeverAppeared(APPEAR_LIMIT));
        }
        std::thread::sleep(POLL);
    }
}

/// 这次请求之后才起来、由系统启动、命令行读得到、里面却没有 `--user-data-dir` 的主进程：参数被丢了。
/// 更早就在的不归我们管（那是后台助手的事）；不是系统启动的（某个进程自己起的子进程）也不算。
fn lost_its_arguments(claude: &ClaudeMain, since: u64) -> bool {
    ffi::pid_start_micros(claude.pid).is_some_and(|started| started >= since)
        && procs::launched_by_system(claude.pid)
        && ffi::pid_args(claude.pid).is_some_and(|args| procs::user_data_dir(&args).is_none())
}

/// 看一眼它打开的文件得出的判断。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    /// 它开着数据目录里的这个文件。
    Confirmed(PathBuf),
    /// 它开着默认数据目录里的这个文件。
    WrongDir(PathBuf),
    NotYet,
}

/// 只要开着默认数据目录里的东西就算不对，哪怕同时也开着我们的数据目录：
/// 和原版同时写同一份数据是这里最要防的事。
fn judge(open: &[PathBuf], data_dir: &Path, default_dir: Option<&Path>) -> Verdict {
    if let Some(default_dir) = default_dir
        && let Some(path) = open.iter().find(|path| path.starts_with(default_dir))
    {
        return Verdict::WrongDir(path.clone());
    }
    match open.iter().find(|path| path.starts_with(data_dir)) {
        Some(path) => Verdict::Confirmed(path.clone()),
        None => Verdict::NotYet,
    }
}

/// 验证的第二步：限时内看到它打开了数据目录里的文件。返回从请求启动算起的用时。
fn confirm(
    pid: i32,
    data_dir: &Path,
    settings: &Settings,
    requested: Instant,
    log: &Log,
) -> Result<Duration, Failure> {
    let begun = Instant::now();
    let mut strikes = 0;
    loop {
        let verdict = ffi::open_file_paths(pid)
            .map(|open| judge(&open, data_dir, settings.default_data_dir.as_deref()));
        match verdict {
            Some(Verdict::Confirmed(path)) => {
                let took = requested.elapsed();
                log.line(format_args!(
                    "pid {pid} has {} open: data folder confirmed in {} ms",
                    path.display(),
                    took.as_millis()
                ));
                return Ok(took);
            }
            Some(Verdict::WrongDir(path)) => {
                strikes += 1;
                if strikes >= WRONG_DIR_STRIKES {
                    log.line(format_args!(
                        "pid {pid} has {} open in the default data folder; ending it",
                        path.display()
                    ));
                    stop(pid, TERM_GRACE, log);
                    return Err(Failure::WrongDataDir(path));
                }
            }
            Some(Verdict::NotYet) | None => strikes = 0,
        }
        if !ffi::pid_alive(pid) {
            return Err(Failure::ExitedEarly);
        }
        if begun.elapsed() >= settings.confirm_limit {
            log.line(format_args!(
                "pid {pid} did not open any file in the data folder in time; ending it"
            ));
            stop(pid, TERM_GRACE, log);
            return Err(Failure::Unconfirmed(settings.confirm_limit));
        }
        std::thread::sleep(CONFIRM_POLL);
    }
}

/// 把一个运行中的实例切到前台。
///
/// 不带“强制新实例”地打开它所在的应用包，系统就只激活已有的那个。参数照样带上：
/// 万一它恰好在这一刻退出，系统会新起一个，那一个也必须用对数据目录。
fn activate(pid: i32, data_dir: &Path) -> Result<(), Failure> {
    let bundle = ffi::pid_path(pid)
        .as_deref()
        .and_then(bundle_of)
        .ok_or_else(|| Failure::Activate(format!("Can't find the app bundle of pid {pid}")))?;
    tools::open_existing(&bundle, &[data_dir_flag(data_dir)]).map_err(Failure::Activate)
}

/// `…/X.app/Contents/MacOS/Claude` → `…/X.app`。
fn bundle_of(executable: &Path) -> Option<PathBuf> {
    let bundle = executable.ancestors().nth(3)?;
    (bundle.extension()? == "app").then(|| bundle.to_owned())
}

/// 结束一个进程：先请它退出，过了宽限时间还在就强杀。返回它是不是真的没了。
pub fn stop(pid: i32, grace: Duration, log: &Log) -> bool {
    if let Err(e) = ffi::terminate(pid) {
        log.line(format_args!("Sending SIGTERM to pid {pid} failed: {e}"));
    }
    if gone_within(pid, grace) {
        return true;
    }
    log.line(format_args!(
        "pid {pid} did not exit within {} ms; killing it",
        grace.as_millis()
    ));
    if let Err(e) = ffi::kill_now(pid) {
        log.line(format_args!("Sending SIGKILL to pid {pid} failed: {e}"));
    }
    let gone = gone_within(pid, KILL_WAIT);
    if !gone {
        log.line(format_args!("pid {pid} is still there after SIGKILL"));
    }
    gone
}

fn gone_within(pid: i32, limit: Duration) -> bool {
    match ffi::wait_for_exit(pid, Some(limit.as_millis() as u64)) {
        Ok(gone) => gone,
        Err(_) => !ffi::pid_alive(pid),
    }
}

/// 等 Claude 退出。事件驱动，平时不占 CPU。
fn watch(pid: i32, log: &Log) {
    if let Err(e) = ffi::wait_for_exit(pid, None) {
        log.line(format_args!(
            "Can't wait for the exit of pid {pid} ({e}); checking once a second instead"
        ));
        while ffi::pid_alive(pid) {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::process::{Command, Stdio};

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    const DATA: &str = "/r/profiles/x/Claude-x";
    const DEFAULT: &str = "/Users/u/Library/Application Support/Claude";

    fn judged(open: &[&str]) -> Verdict {
        judge(&paths(open), Path::new(DATA), Some(Path::new(DEFAULT)))
    }

    #[test]
    fn a_file_in_the_data_dir_confirms_it() {
        let lock = "/r/profiles/x/Claude-x/Local Storage/leveldb/LOCK";
        assert_eq!(
            judged(&["/dev/null", "/usr/lib/dyld", lock]),
            Verdict::Confirmed(PathBuf::from(lock))
        );
    }

    #[test]
    fn nothing_relevant_open_means_not_yet() {
        assert_eq!(judged(&[]), Verdict::NotYet);
        // 名字相近的兄弟目录都不算：关闭自更新的配置目录、别的 profile、以默认目录名开头的别的目录。
        assert_eq!(
            judged(&[
                "/r/profiles/x/Claude-x-3p/configLibrary/_meta.json",
                "/r/profiles/y/Claude-y/config.json",
                "/Users/u/Library/Application Support/Claude-personal/config.json",
                "/r/Copies.noindex/x.app/Contents/Resources/app.asar",
            ]),
            Verdict::NotYet
        );
    }

    #[test]
    fn a_file_in_the_default_dir_means_the_flag_was_ignored() {
        let theirs = "/Users/u/Library/Application Support/Claude/Local Storage/leveldb/LOCK";
        assert_eq!(judged(&[theirs]), Verdict::WrongDir(PathBuf::from(theirs)));
        // 同时开着我们的数据目录也不行。
        assert_eq!(
            judged(&["/r/profiles/x/Claude-x/config.json", theirs]),
            Verdict::WrongDir(PathBuf::from(theirs))
        );
    }

    #[test]
    fn without_a_known_default_dir_only_the_data_dir_counts() {
        let theirs = "/Users/u/Library/Application Support/Claude/config.json";
        assert_eq!(
            judge(&paths(&[theirs]), Path::new(DATA), None),
            Verdict::NotYet
        );
    }

    #[test]
    fn bundle_is_found_from_the_main_executable() {
        assert_eq!(
            bundle_of(Path::new(
                "/r/Copies.noindex/工作1.app/Contents/MacOS/Claude"
            )),
            Some(PathBuf::from("/r/Copies.noindex/工作1.app"))
        );
        assert_eq!(bundle_of(Path::new("/usr/bin/Claude")), None);
        assert_eq!(bundle_of(Path::new("/a/b/c/Claude")), None);
    }

    #[test]
    fn the_flag_carries_the_data_dir_verbatim() {
        assert_eq!(
            data_dir_flag(Path::new("/a b/Claude-工作1")),
            OsString::from("--user-data-dir=/a b/Claude-工作1")
        );
    }

    #[test]
    fn settings_have_sane_defaults() {
        // 测试进程里没有设这两个环境变量时：15 秒，默认目录在 HOME 下面。
        if std::env::var_os(ENV_CONFIRM_SECS).is_none()
            && std::env::var_os(ENV_DEFAULT_DATA).is_none()
        {
            let settings = Settings::from_env().expect("读设置");
            assert_eq!(settings.confirm_limit, CONFIRM_LIMIT);
            let default_dir = settings.default_data_dir.expect("有 HOME 就有默认目录");
            assert!(default_dir.ends_with("Library/Application Support/Claude"));
        }
    }

    #[test]
    fn a_process_that_ignores_sigterm_is_killed() {
        let dir = TestDir::new("guard-stop");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        let log = Log::for_profile(&places, "x");
        // 不理 SIGTERM、一直等输入的 shell。输入管道在我们手里，测试结束（哪怕失败）它也会自己退出。
        let mut child = Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; read line"])
            .stdin(Stdio::piped())
            .spawn()
            .expect("起不了 sh");
        let pid = child.id() as i32;
        // 等它把 trap 设好。
        std::thread::sleep(Duration::from_millis(300));
        let begun = Instant::now();
        assert!(stop(pid, Duration::from_millis(300), &log));
        assert!(begun.elapsed() >= Duration::from_millis(300));
        let status = child.wait().expect("收不回 sh");
        assert!(!status.success());
        let text = std::fs::read_to_string(log.path()).expect("读日志");
        assert!(text.contains("killing it"), "{text}");
    }

    #[test]
    fn a_process_that_obeys_sigterm_is_not_killed() {
        let dir = TestDir::new("guard-stop-polite");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        let log = Log::for_profile(&places, "x");
        let mut child = Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("起不了 sleep");
        assert!(stop(child.id() as i32, Duration::from_secs(5), &log));
        child.wait().expect("收不回 sleep");
        assert!(!tools::exists(log.path()), "正常退出不该留下日志");
    }
}
