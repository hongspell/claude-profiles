//! 叠加层：给一个进程的窗口画边框的那个界面进程的主体。
//!
//! 节奏：平时半秒对一次账；有事（鼠标按下松开、切换应用、切换空间、
//! 屏幕变了）马上对一次，接下来一小会儿对得快一些；睡眠、锁屏的时候完全不碰窗口。
//!
//! 该做什么由 `track` 里的纯逻辑决定，这里只负责三件事：把窗口服务器此刻的样子拿来给它看，
//! 把它说的动作做到边框窗口上，以及数自己名下的窗口——超过上限就退出，窗口由系统一次收干净。

use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::process::ExitCode;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSApplicationDidChangeScreenParametersNotification, NSEvent, NSEventMask, NSRunningApplication,
    NSWindowCollectionBehavior, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidHideApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidUnhideApplicationNotification,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSFileHandle, NSFileHandleDataAvailableNotification,
    NSNotificationCenter, NSString, NSTimer,
};

use super::Subscription;
use super::border::{self, Border, Style};
use super::hotkey::HotKey;
use super::status::{Account, Choice, Content, Notice, Status};
use super::windows;
use crate::advise;
use crate::audit;
use crate::bundle::Bundle;
use crate::ffi;
use crate::geom::Rect;
use crate::log::Log;
use crate::look::{self, Look, Shortcut};
use crate::pause::{Pause, Reason};
use crate::procs;
use crate::profile::{Places, Profile};
use crate::tools;
use crate::track::{self, Action, MAX_BORDERS, Note, Tracker};

/// 界面进程因为“自己的窗口太多”而退出时用的退出码。监护进程看到它就不再把边框开回来。
pub const EXIT_TOO_MANY_WINDOWS: u8 = 75;
/// 除了边框，界面进程还可以有这么多个别的窗口（菜单栏项、打开着的菜单之类）。
pub const SPARE_WINDOWS: usize = 4;

/// 界面进程活多少秒就自己退出。测试用。
pub const ENV_SECS: &str = "CLAUDE_PROFILES_UI_SECS";
/// 设了就把每个动作都记进日志。
pub const ENV_VERBOSE: &str = "CLAUDE_PROFILES_UI_VERBOSE";
/// 测试钩子，见 [`Hooks`]：`何时:多久`、`何时:几个`（毫秒），以及“不理会锁屏”。
pub const ENV_TEST_PAUSE: &str = "CLAUDE_PROFILES_UI_TEST_PAUSE";
pub const ENV_TEST_LEAK: &str = "CLAUDE_PROFILES_UI_TEST_LEAK";
pub const ENV_TEST_DEAF: &str = "CLAUDE_PROFILES_UI_TEST_DEAF";

/// 平时隔多久对一次账。
const BASE_MS: u64 = 500;
/// 有事的时候隔多久对一次账。
const FAST_MS: u64 = 33;
/// 一件事之后，快节奏维持多久。
const HURRY_MS: u64 = 700;
/// 暂停着、或者没有东西要画的时候，隔多久看一眼。
const IDLE_MS: u64 = 2000;
/// 隔多久把自己名下的窗口全数一遍（包括不在屏幕上的）。
const CENSUS_MS: u64 = 5000;
/// 隔多久重新看一遍菜单栏项该是什么样（有没有新的告警）。菜单每次点开之前另外现算一遍。
const STATUS_MS: u64 = 30_000;
/// 菜单栏图标归谁放的那把锁，在根目录下。
const MENU_LOCK: &str = "menubar.lock";
/// 叫系统把 Claude 切到前台之后，过多久看它切过去没有。
const FRONT_CHECK_SECS: f64 = 0.4;

/// 日志写到哪里。
pub enum Sink {
    File(Log),
    Stdout,
}

/// 测试用的钩子。平时全是空的。
#[derive(Debug, Default, Clone, Copy)]
pub struct Hooks {
    /// 起来这么多毫秒之后人为暂停，再过这么多毫秒恢复。
    pub pause: Option<(u64, u64)>,
    /// 起来这么多毫秒之后，在池子外面多建这么多个窗口（模拟“窗口漏了”）。
    pub leak: Option<(u64, usize)>,
    /// 不听系统的“睡眠、锁屏”通知，也不看锁屏状态。测试可能正好在锁着屏的时候跑，
    /// 那时候照规矩边框是不许动的，测试就没法测了。
    pub deaf: bool,
}

pub struct Config {
    /// 给哪个进程的窗口画边框。
    pub pid: i32,
    /// 标签上写的名字。
    pub name: String,
    pub look: Look,
    /// 有的话，它的外观设置文件一改就重读。
    pub profile: Option<Profile>,
    /// 有的话，菜单里会提示“原版已经是新版本”。
    pub places: Option<Places>,
    /// 有的话，菜单里会列出事后检查发现的问题。
    pub sources: Option<audit::Sources>,
    /// 有的话，这个进程不再是我们的父进程时就退出。
    pub parent: Option<i32>,
    /// 标准输入是监护进程给的一根管道：那一头一关（它要我们走，或者它自己没了），马上收尾退出。
    pub hangup: bool,
    /// 有的话，过这么多秒自己退出。
    pub lifetime: Option<u64>,
    pub sink: Sink,
    /// 每个动作都记一行（探测和测试用）。
    pub verbose: bool,
    /// 试验用：边框窗口在各个空间里的表现。平时不给。
    pub behavior: Option<usize>,
    /// 许不许画边框。上一个界面进程因为窗口太多退出之后，再起的这个就不许了。
    pub borders: bool,
    pub hooks: Hooks,
}

struct Overlay {
    mtm: MainThreadMarker,
    config: Config,
    me: i32,
    started: Instant,
    look: Cell<Look>,
    look_stamp: Cell<Option<SystemTime>>,
    tracker: RefCell<Tracker>,
    /// 边框窗口的池子。第几个就是 `track` 里说的第几个槽。只往后添，从不删。
    borders: RefCell<Vec<Border>>,
    /// 测试钩子多建出来的窗口。
    leaked: RefCell<Vec<Border>>,
    /// 菜单栏项。第一次要它的时候才建，之后只显示、隐藏、换样子。
    status: RefCell<Option<Rc<Status>>>,
    /// 下一次重新看菜单栏项的时候。
    status_due: Cell<u64>,
    /// 菜单栏里只留一个图标：拿着这把锁的那个界面进程放。它退出，锁自己松开，别的进程下一轮接手。
    menu_lock: RefCell<Option<std::fs::File>>,
    pause: RefCell<Pause>,
    /// 快节奏维持到什么时候。
    hurry_until: Cell<u64>,
    /// 下一次全数窗口的时候。
    census_due: Cell<u64>,
    /// 下一次对账的定时器。同一时刻只有一个。
    pending: RefCell<Option<Retained<NSTimer>>>,
    standing_down: Cell<bool>,
    /// 外观在暂停期间改了，边框还没换样子：恢复之后补上。
    redress: Cell<bool>,
    /// 经 LaunchServices 切到前台的那一次还没回来。
    front_busy: Arc<AtomicBool>,
    ticks: Cell<u64>,
    clicks: Cell<u64>,
    /// 订阅的凭据和鼠标监听：留到进程结束。
    keep: RefCell<Vec<Subscription>>,
    monitor: RefCell<Option<Retained<AnyObject>>>,
    /// 全局快捷键：上一次试着登记的是哪一组，和登记成了的那个。
    /// 记着试过的，登记不上（别的程序占了）就不会每次对账都再试、再报一遍。
    hotkey: RefCell<(Option<Shortcut>, Option<HotKey>)>,
}

impl Overlay {
    fn new(mtm: MainThreadMarker, config: Config) -> Self {
        let look = config.look;
        let look_stamp = config.profile.as_ref().and_then(look::modified);
        Self {
            mtm,
            config,
            me: std::process::id() as i32,
            started: Instant::now(),
            look: Cell::new(look),
            look_stamp: Cell::new(look_stamp),
            tracker: RefCell::new(Tracker::new(MAX_BORDERS)),
            borders: RefCell::new(Vec::new()),
            leaked: RefCell::new(Vec::new()),
            status: RefCell::new(None),
            status_due: Cell::new(0),
            menu_lock: RefCell::new(None),
            pause: RefCell::new(Pause::default()),
            hurry_until: Cell::new(0),
            census_due: Cell::new(0),
            pending: RefCell::new(None),
            standing_down: Cell::new(false),
            redress: Cell::new(false),
            front_busy: Arc::new(AtomicBool::new(false)),
            ticks: Cell::new(0),
            clicks: Cell::new(0),
            keep: RefCell::new(Vec::new()),
            monitor: RefCell::new(None),
            hotkey: RefCell::new((None, None)),
        }
    }

    /// 从起来到现在过了多少毫秒。系统睡着的那段时间不算。
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn say(&self, text: impl Display) {
        match &self.config.sink {
            Sink::File(log) => log.line(text),
            Sink::Stdout => println!("{text}"),
        }
    }

    fn detail(&self, text: impl Display) {
        if self.config.verbose {
            self.say(text);
        }
    }

    fn finish(&self, why: &str, code: u8) -> ! {
        let tally = self.tracker.borrow().tally();
        self.detail(format_args!(
            "tally created={} placed={} hidden={} raised={} realigned={} given_up={} ticks={} clicks={}",
            tally.created,
            tally.placed,
            tally.hidden,
            tally.raised,
            tally.realigned,
            tally.given_up,
            self.ticks.get(),
            self.clicks.get()
        ));
        self.say(format_args!(
            "UI process finished: {why}. Border windows created {}, shown {} times, hidden {} times, reordered {} times, realigned {} times; reconciled {} times, mouse events received {}",
            tally.created,
            tally.placed,
            tally.hidden,
            tally.raised,
            tally.realigned,
            self.ticks.get(),
            self.clicks.get()
        ));
        std::process::exit(i32::from(code))
    }

    fn behavior(&self) -> NSWindowCollectionBehavior {
        match self.config.behavior {
            Some(bits) => NSWindowCollectionBehavior(bits),
            // 哪个空间都在、切换空间和调度中心里不跟着别的窗口动、全屏应用的空间里也能出现。
            None => {
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
            }
        }
    }

    /// 过 `ms` 毫秒对一次账。已经定好的那一次作废。
    fn schedule(self: &Rc<Self>, ms: u64) {
        if let Some(old) = self.pending.borrow_mut().take() {
            old.invalidate();
        }
        let this = self.clone();
        let timer = super::after(ms as f64 / 1000.0, move || this.tick());
        *self.pending.borrow_mut() = Some(timer);
    }

    /// 出了件可能让窗口变样的事：马上对一次账，接下来一小会儿对得快一些。
    fn poke(self: &Rc<Self>) {
        self.hurry_until.set(self.now() + HURRY_MS);
        self.schedule(0);
    }

    fn pause(self: &Rc<Self>, reason: Reason) {
        if self.config.hooks.deaf && reason != Reason::Test {
            return;
        }
        let began = self.pause.borrow_mut().set(reason, self.now());
        if began {
            self.say(format_args!(
                "Paused ({}): leaving the windows alone",
                reason.text()
            ));
        }
    }

    fn resume(self: &Rc<Self>, reason: Reason) {
        let ended = self.pause.borrow_mut().clear(reason);
        if ended {
            self.say(format_args!(
                "Resumed ({} ended): aligning once",
                reason.text()
            ));
            self.poke();
        }
    }

    fn window_limit(&self) -> usize {
        self.borders.borrow().len() + SPARE_WINDOWS
    }

    fn too_many(&self, count: usize) -> ! {
        let why = format!(
            "It owns {count} windows, over the limit of {} ({} borders plus {SPARE_WINDOWS} spare); turning the window border off",
            self.window_limit(),
            self.borders.borrow().len()
        );
        self.finish(&why, EXIT_TOO_MANY_WINDOWS)
    }

    /// 把自己名下的窗口全数一遍，不在屏幕上的也算。
    fn census(&self, now: u64) {
        self.census_due.set(now + CENSUS_MS);
        let Some(all) = windows::all() else { return };
        let mine = all.iter().filter(|window| window.pid == self.me).count();
        self.detail(format_args!(
            "census windows={mine} limit={}",
            self.window_limit()
        ));
        if mine > self.window_limit() {
            self.too_many(mine);
        }
    }

    /// 外观设置文件改过就重读，已经有的边框当场换样子。
    fn reload_look(&self) {
        let Some(profile) = &self.config.profile else {
            return;
        };
        let stamp = look::modified(profile);
        if stamp == self.look_stamp.get() {
            return;
        }
        self.look_stamp.set(stamp);
        self.adopt_look(look::load(profile));
    }

    /// 换成新的外观设置：已经有的边框当场换样子，菜单栏项下一次对账时跟上。
    fn adopt_look(&self, fresh: Look) {
        if fresh == self.look.get() {
            return;
        }
        self.look.set(fresh);
        self.say(format_args!("Appearance settings changed: {fresh}"));
        if self.pause.borrow().active() {
            // 暂停着就不碰窗口，换样子也算碰：记下来，恢复之后补。
            self.redress.set(true);
        } else {
            self.dress_all();
        }
        self.status_due.set(0);
    }

    /// 让登记着的全局快捷键跟上设置：换了就先注销旧的再登记新的，清掉了就只注销。
    fn sync_hotkey(self: &Rc<Self>) {
        let wanted = self.look.get().shortcut;
        if self.hotkey.borrow().0 == wanted {
            return;
        }
        // 先放掉旧的：同一组键换个修饰键再登记，旧的还占着就会撞上自己。
        *self.hotkey.borrow_mut() = (wanted, None);
        let Some(keys) = wanted else {
            self.say("Shortcut cleared");
            return;
        };
        let this = self.clone();
        match HotKey::register(keys, move || {
            this.detail("shortcut pressed");
            this.bring_to_front();
        }) {
            Ok(key) => {
                self.hotkey.borrow_mut().1 = Some(key);
                self.say(format_args!("Shortcut {keys} brings this Claude to the front"));
            }
            Err(status) => self.say(format_args!(
                "Couldn't register the shortcut {keys} (system error {status}): another app may already use it"
            )),
        }
    }

    fn dress_all(&self) {
        self.redress.set(false);
        let style = Style::of(&self.look.get(), &self.config.name);
        for border in self.borders.borrow().iter() {
            border.dress(&style);
        }
    }

    /// 菜单里该写什么。只读几个小文件。
    fn content(&self) -> Content {
        let look = self.look.get();
        let mut title = self.config.name.clone();
        let mut notices = Vec::new();
        if !self.config.borders {
            notices.push(Notice::new(
                "Borders are off until this profile is reopened (too many overlay windows piled up, so none are drawn for the rest of this run)",
            ));
        }
        if let Some(profile) = &self.config.profile {
            let copy = Bundle::read(&profile.copy_path());
            if let Bundle::Present(version) = &copy {
                title = format!("{title} · Claude {version}");
            }
            if let Some(sources) = &self.config.sources {
                notices.extend(
                    audit::check(profile, sources)
                        .iter()
                        .map(|finding| Notice::new(finding.menu_text())),
                );
            }
            if let Some(places) = &self.config.places
                && let (Bundle::Present(copy), Bundle::Present(original)) =
                    (&copy, Bundle::read(&places.original))
                && *copy < original
            {
                notices.push(Notice::new(format!(
                    "Claude {original} is installed; reopen this profile to use it (running {copy})"
                )));
            }
        }
        Content {
            title,
            notices,
            border: look.border,
            label: look.label,
            borders_allowed: self.config.borders,
            shortcut: look.shortcut.map(Shortcut::symbols).unwrap_or_default(),
            accounts: self.accounts(),
        }
    }

    /// 所有账号现在各用了多少。只有一个账号就不列（上面那行已经是它）。
    fn accounts(&self) -> Vec<Account> {
        let Some(places) = &self.config.places else {
            return Vec::new();
        };
        let running = procs::claude_mains();
        let now = wall_ms();
        let read: Vec<_> = crate::wrapper::names(places)
            .into_iter()
            .filter_map(|name| {
                let profile = Profile::new(&places.root, &name).ok()?;
                let folder = profile.data_dir();
                Some((
                    look::load(&profile).color,
                    running.iter().any(|main| main.uses(&folder)),
                    crate::usage::read(&folder, now),
                    name,
                ))
            })
            .collect();
        if read.len() < 2 {
            return Vec::new();
        }
        let pressures: Vec<_> = read
            .iter()
            .map(|(_, _, usage, _)| usage.as_ref().and_then(advise::pressure))
            .collect();
        let best = advise::roomiest(&pressures);
        read.into_iter()
            .enumerate()
            .map(|(index, (color, running, usage, name))| {
                let brief = usage
                    .as_ref()
                    .map(|usage| advise::brief(usage, now))
                    .unwrap_or_default();
                Account {
                    name,
                    color,
                    running,
                    used: brief.used,
                    detail: brief.detail,
                    early: brief.early,
                    best: best == Some(index),
                }
            })
            .collect()
    }

    /// 把这个 profile 现在的额度记一笔（变了才记）：统计窗口里的那条额度曲线就是这么攒出来的。
    fn note_limits(&self) {
        let Some(profile) = &self.config.profile else {
            return;
        };
        let Some(usage) = crate::usage::read(&profile.data_dir(), wall_ms()) else {
            return;
        };
        let level = (usage.at_ms, usage.five_hour, usage.weekly);
        if let Err(e) = crate::stats::note_level(&super::figures::limits_path(profile), level) {
            self.detail(format_args!("limits: {e}"));
        }
    }

    /// 菜单栏的图标归不归这个进程放。几个 profile 同时开着也只留一个：谁先拿到锁谁放。
    /// 不知道东西放在哪（探测、测试）就没有别人，算自己的。
    fn owns_menu(&self) -> bool {
        let Some(places) = &self.config.places else {
            return true;
        };
        if self.menu_lock.borrow().is_some() {
            return true;
        }
        match tools::try_lock(&places.root.join(MENU_LOCK)) {
            Ok(Some(file)) => {
                *self.menu_lock.borrow_mut() = Some(file);
                true
            }
            Ok(None) => false,
            // 锁文件开不了：宁可多一个图标，也不要一个都没有。
            Err(e) => {
                self.detail(format_args!("menu lock: {e}"));
                true
            }
        }
    }

    /// 让菜单栏项和现在的设置、现在的告警对上。设置里关了它就藏起来。
    fn refresh_status(self: &Rc<Self>) {
        self.status_due.set(self.now() + STATUS_MS);
        self.note_limits();
        let look = self.look.get();
        let existing = self.status.borrow().clone();
        if !look.menu {
            // 自己不要图标了：把位置让出来，别的开着的 profile 可以放。
            self.menu_lock.borrow_mut().take();
        }
        if !look.menu || !self.owns_menu() {
            if let Some(status) = existing {
                status.show(false);
            }
            return;
        }
        let status = match existing {
            Some(status) => status,
            None => {
                let opening = Rc::downgrade(self);
                let chosen = Rc::downgrade(self);
                let status = Rc::new(Status::new(
                    self.mtm,
                    look::letter(&self.config.name),
                    self.config
                        .profile
                        .as_ref()
                        .map(|profile| profile.copy_path())
                        .as_deref(),
                    &format!("profile-{}", self.config.name),
                    // 左键不接手：打开面板，账号都列在里面。
                    || false,
                    move || {
                        if let Some(this) = opening.upgrade() {
                            this.refresh_status();
                        }
                    },
                    move |choice| {
                        if let Some(this) = chosen.upgrade() {
                            this.chosen(choice);
                        }
                    },
                ));
                self.say("Menu bar item added");
                *self.status.borrow_mut() = Some(status.clone());
                status
            }
        };
        let content = self.content();
        self.detail(format_args!(
            "status title={:?} notices={:?} border={} label={} allowed={}",
            content.title,
            content
                .notices
                .iter()
                .map(|notice| notice.short.as_str())
                .collect::<Vec<_>>(),
            content.border,
            content.label,
            content.borders_allowed
        ));
        status.show(true);
        status.badge(look.color, !content.notices.is_empty());
        status.fill(&content);
    }

    /// 菜单里点了一项。
    fn chosen(self: &Rc<Self>, choice: Choice) {
        let flip = |look: &mut Look| match choice {
            Choice::Border => look.border = !look.border,
            Choice::Label => look.label = !look.label,
            Choice::Front | Choice::Manage | Choice::Quit | Choice::Switch(_) => {}
        };
        match (choice, &self.config.profile) {
            (Choice::Switch(index), _) => self.switch_to(index),
            (Choice::Front, _) => self.bring_to_front(),
            (Choice::Manage, _) => {
                self.open_manager();
            }
            (Choice::Quit, _) => self.quit_claude(),
            // 设置写回文件：下次启动还是这样，命令行里看到的也是这样。
            (_, Some(profile)) => {
                let mut look = look::load(profile);
                flip(&mut look);
                match look::save(profile, &look) {
                    Ok(()) => self.reload_look(),
                    Err(e) => self.say(format_args!("Can't save the appearance settings: {e}")),
                }
            }
            (_, None) => {
                let mut look = self.look.get();
                flip(&mut look);
                self.adopt_look(look);
            }
        }
        self.poke();
    }

    /// 切到面板里第几个账号：是自己就把窗口切到前台；是别的就打开它的包装应用，
    /// 和点 Dock 图标一样（开着就切过去，没开就由它的监护进程起）。
    fn switch_to(self: &Rc<Self>, index: usize) {
        let Some(places) = &self.config.places else {
            return;
        };
        let Some(name) = crate::wrapper::names(places).into_iter().nth(index) else {
            return;
        };
        if name == self.config.name {
            self.bring_to_front();
            return;
        }
        let wrapper = places.wrapper_path(&name);
        self.say(format_args!("Switch to {name}"));
        // `open` 要等对方应答，放到另一个线程去，不卡界面。
        let _ = std::thread::Builder::new().spawn(move || {
            let _ = tools::open_file(&wrapper);
        });
    }

    /// 打开管理窗口并让它选中这个 profile。不知道东西放在哪（探测、测试）就做不了，返回假。
    ///
    /// 要选中谁先写在一个小文件里，管理窗口（已经开着的或者刚起来的）自己会来读。
    fn open_manager(&self) -> bool {
        let Some(places) = &self.config.places else {
            return false;
        };
        let _ = std::fs::write(crate::manager::select_path(places), &self.config.name);
        let bundle = crate::manager::path(places);
        let opened = if tools::exists(&bundle) {
            // 已经开着就切到前台，没开就打开。
            tools::open_existing(&bundle, &[])
        } else {
            // 没装成应用包：直接起这个程序自己的管理窗口。
            std::env::current_exe()
                .map_err(|e| e.to_string())
                .and_then(|me| {
                    std::process::Command::new(me)
                        .arg("manager")
                        .env(crate::profile::ENV_ROOT, &places.root)
                        .env(crate::profile::ENV_ORIGINAL, &places.original)
                        .env(crate::profile::ENV_APPS, &places.apps)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                })
        };
        if let Err(e) = &opened {
            self.say(format_args!("Can't open the manager window: {e}"));
        }
        self.detail(format_args!("manager opened={}", opened.is_ok()));
        true
    }

    /// 请这个 profile 的 Claude 退出（和在它里面按 ⌘Q 一样，它可以先收尾）。
    fn quit_claude(&self) {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(self.config.pid);
        let asked = app.is_some_and(|app| app.terminate());
        self.detail(format_args!("quit asked={asked}"));
    }

    /// 把我们跟的那个应用切到前台。
    fn bring_to_front(self: &Rc<Self>) {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(self.config.pid);
        let asked = app.as_ref().is_some_and(|app| {
            app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
        });
        self.detail(format_args!("front asked={asked}"));
        // 系统可以不照办（它不一定让一个没在前台的程序把别人推到前台）。过一会儿看一眼，
        // 没切过去就走点 Dock 图标的那条路。
        let this = self.clone();
        let _ = super::after(FRONT_CHECK_SECS, move || {
            let active = app.as_ref().is_some_and(|app| app.isActive());
            this.detail(format_args!("front active={active}"));
            if !active {
                this.front_through_launch_services();
            }
        });
    }

    fn front_through_launch_services(&self) {
        let Some(profile) = &self.config.profile else {
            return;
        };
        if !ffi::pid_alive(self.config.pid) {
            return;
        }
        // 上一次还没回来就不再叫：点得再多也只有一个线程在等。
        if self.front_busy.swap(true, Ordering::SeqCst) {
            return;
        }
        // 有包装应用就打开它，和点 Dock 图标完全一样：由监护进程在锁里决定是切到前台还是新起一个。
        // 这样即使 Claude 恰好在这一刻退出，也不会冒出一个没人看着的实例。
        let wrapper = self
            .config
            .places
            .as_ref()
            .map(|places| places.wrapper_path(profile.name()))
            .filter(|path| path.is_dir());
        let copy = profile.copy_path();
        let mut flag = std::ffi::OsString::from(procs::USER_DATA_DIR_FLAG);
        flag.push(profile.data_dir());
        self.say(format_args!(
            "Bring to front: asking it directly did not work; trying again through {}",
            if wrapper.is_some() {
                "the wrapper app"
            } else {
                "LaunchServices"
            }
        ));
        let busy = self.front_busy.clone();
        // `open` 要等对方应答，放到另一个线程去，不卡界面。
        let spawned = std::thread::Builder::new().spawn(move || {
            let _ = match &wrapper {
                Some(wrapper) => tools::open_file(wrapper),
                None => tools::open_existing(&copy, &[flag]),
            };
            busy.store(false, Ordering::SeqCst);
        });
        if spawned.is_err() {
            self.front_busy.store(false, Ordering::SeqCst);
        }
    }

    /// 跟踪规则记下的事写进日志。它们都是“只记日志、不折腾”的那一类。
    fn report_notes(&self) {
        let notes = self.tracker.borrow_mut().take_notes();
        for note in notes {
            match note {
                Note::Misplaced {
                    target,
                    wanted,
                    actual,
                } => self.say(format_args!(
                    "Can't place the border where window {target} is (wanted {wanted}, got {actual}): hiding it until the window moves"
                )),
                Note::Misordered { target, front } => self.say(format_args!(
                    "Can't order the border right above window {target} (window {} is in front of it): leaving it until the order changes",
                    front.map_or_else(|| "none".to_owned(), |id| id.to_string())
                )),
                Note::Overflow { targets, cap } => self.say(format_args!(
                    "{targets} windows need a border and there can be at most {cap} borders: the rest get none"
                )),
            }
        }
    }

    /// 把所有边框收起来（不销毁），等条件变了再说。
    fn stand_down(&self, why: &str) {
        if !self.standing_down.replace(true) {
            self.detail(format_args!("stand-down {why}"));
        }
        let actions = self.tracker.borrow_mut().stand_down();
        self.apply(&actions);
    }

    fn apply(&self, actions: &[Action]) {
        if actions.is_empty() {
            return;
        }
        let height = super::main_height(self.mtm);
        let displays = super::displays(self.mtm);
        let style = Style::of(&self.look.get(), &self.config.name);
        for action in actions {
            match *action {
                Action::Create { slot } => {
                    let border = Border::new(self.mtm, self.behavior());
                    let number = border.number();
                    let count = {
                        let mut borders = self.borders.borrow_mut();
                        borders.push(border);
                        borders.len()
                    };
                    if let Some(number) = number {
                        self.tracker.borrow_mut().created(slot, number);
                    }
                    self.say(format_args!(
                        "Created border window number {count} (window id {})",
                        number.unwrap_or(0)
                    ));
                    self.detail(format_args!(
                        "create slot={slot} window={}",
                        number.unwrap_or(0)
                    ));
                }
                Action::Hide { slot } => {
                    if let Some(border) = self.borders.borrow().get(slot) {
                        border.hide();
                    }
                    self.detail(format_args!("hide slot={slot}"));
                }
                Action::Place {
                    slot,
                    target,
                    bounds,
                } => {
                    let Some(height) = height else { continue };
                    let radius = if track::fills_a_display(bounds, &displays) {
                        0.0
                    } else {
                        border::window_corner_radius()
                    };
                    if let Some(border) = self.borders.borrow().get(slot) {
                        border.place(bounds.flipped(height), &style, radius, target);
                    }
                    self.detail(format_args!(
                        "place slot={slot} target={target} at={bounds} radius={radius}"
                    ));
                }
                Action::Raise { slot, target } => {
                    if let Some(border) = self.borders.borrow().get(slot) {
                        border.raise(target);
                    }
                    self.detail(format_args!("raise slot={slot} target={target}"));
                }
            }
        }
    }

    /// 对一次账。
    fn tick(self: &Rc<Self>) {
        let now = self.now();
        self.ticks.set(self.ticks.get() + 1);
        if !ffi::pid_alive(self.config.pid) {
            self.finish("the process it follows has exited", 0);
        }
        if let Some(parent) = self.config.parent
            && ffi::parent_pid() != parent
        {
            self.finish("the guard is gone", 0);
        }
        self.reload_look();
        self.sync_hotkey();

        if self.pause.borrow().active() {
            // 暂停着：不碰窗口。只是隔一阵直接问一次系统，免得漏了“恢复”的通知就一直停着。
            if let Some(seen) = windows::session() {
                let lifted = self.pause.borrow_mut().review(now, seen);
                for reason in &lifted {
                    self.say(format_args!(
                        "No notification that “{}” ended; lifting it based on the system's current state",
                        reason.text()
                    ));
                }
                if !lifted.is_empty() && !self.pause.borrow().active() {
                    self.say("Resumed: aligning once");
                    self.poke();
                    return;
                }
            }
            self.schedule(IDLE_MS);
            return;
        }

        if self.redress.get() {
            self.dress_all();
        }
        if now >= self.status_due.get() {
            self.refresh_status();
        }
        // 不画边框的时候也照样数自己的窗口：上限管的是这个进程，不只是边框。
        if now >= self.census_due.get() {
            self.census(now);
        }
        let look = self.look.get();
        if !self.config.borders || !(look.border || look.label) {
            self.stand_down("border and label are both off");
            self.schedule(IDLE_MS);
            return;
        }
        let Some(list) = windows::on_screen() else {
            self.schedule(BASE_MS);
            return;
        };
        self.standing_down.set(false);
        let kept = self.tracker.borrow().bound();
        let targets = track::targets(&list, self.config.pid, &kept);
        let mine: Vec<(u32, Rect)> = list
            .iter()
            .filter(|window| window.pid == self.me)
            .map(|window| (window.id, window.bounds))
            .collect();
        if mine.len() > self.window_limit() {
            self.too_many(mine.len());
        }
        let actions = self.tracker.borrow_mut().observe(now, &targets, &mine);
        let created = actions
            .iter()
            .any(|action| matches!(action, Action::Create { .. }));
        self.apply(&actions);
        self.report_notes();
        if created || now >= self.census_due.get() {
            self.census(now);
        }
        let busy = self.tracker.borrow().unsettled()
            || now < self.hurry_until.get()
            || NSEvent::pressedMouseButtons() != 0;
        self.schedule(if busy { FAST_MS } else { BASE_MS });
    }

    fn subscribe(self: &Rc<Self>) {
        let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
        let mut keep = Vec::new();

        // 这些事之后窗口的样子可能变了：马上对一次账。
        // SAFETY: AppKit 导出的通知名常量，进程存续期间一直有效。
        let nudges = unsafe {
            [
                NSWorkspaceDidActivateApplicationNotification,
                NSWorkspaceActiveSpaceDidChangeNotification,
                NSWorkspaceDidHideApplicationNotification,
                NSWorkspaceDidUnhideApplicationNotification,
                // 有应用退出了：也许就是我们跟的那个，对账时会发现并跟着结束。
                NSWorkspaceDidTerminateApplicationNotification,
            ]
        };
        for name in nudges {
            let this = self.clone();
            keep.push(super::on(&workspace, name, move || this.poke()));
        }
        let this = self.clone();
        keep.push(super::on(
            &NSNotificationCenter::defaultCenter(),
            // SAFETY: 同上。
            unsafe { NSApplicationDidChangeScreenParametersNotification },
            move || this.poke(),
        ));

        // 成对的“暂停 / 恢复”。
        // SAFETY: 同上。
        let pairs = unsafe {
            [
                (
                    NSWorkspaceWillSleepNotification,
                    NSWorkspaceDidWakeNotification,
                    Reason::Asleep,
                ),
                (
                    NSWorkspaceScreensDidSleepNotification,
                    NSWorkspaceScreensDidWakeNotification,
                    Reason::ScreensOff,
                ),
                (
                    NSWorkspaceSessionDidResignActiveNotification,
                    NSWorkspaceSessionDidBecomeActiveNotification,
                    Reason::Away,
                ),
            ]
        };
        for (begin, end, reason) in pairs {
            let this = self.clone();
            keep.push(super::on(&workspace, begin, move || this.pause(reason)));
            let this = self.clone();
            keep.push(super::on(&workspace, end, move || this.resume(reason)));
        }
        // 锁屏和解锁没有 AppKit 的通知，系统是在“分布式通知”里说的。
        let everyone = NSDistributedNotificationCenter::defaultCenter();
        let this = self.clone();
        keep.push(super::on(
            &everyone,
            &NSString::from_str("com.apple.screenIsLocked"),
            move || this.pause(Reason::Locked),
        ));
        let this = self.clone();
        keep.push(super::on(
            &everyone,
            &NSString::from_str("com.apple.screenIsUnlocked"),
            move || this.resume(Reason::Locked),
        ));
        // 监护进程拿着我们标准输入的另一头。Claude 一退出它就把那头关掉，它自己没了那头也会关：
        // 我们这边读到“没有了”就收尾。不用等下一次对账，也不用为这个去轮询。
        if self.config.hangup {
            let stdin = NSFileHandle::fileHandleWithStandardInput();
            let this = self.clone();
            let handle = stdin.clone();
            keep.push(super::on(
                &NSNotificationCenter::defaultCenter(),
                // SAFETY: Foundation 导出的通知名常量，进程存续期间一直有效。
                unsafe { NSFileHandleDataAvailableNotification },
                move || {
                    if handle.availableData().length() == 0 {
                        this.finish("the guard told it to stop", 0);
                    }
                    // 管道里不该有别的东西；真有的话读掉，接着等。
                    handle.waitForDataInBackgroundAndNotify();
                },
            ));
            stdin.waitForDataInBackgroundAndNotify();
        }
        *self.keep.borrow_mut() = keep;

        // 别的应用里的鼠标按下和松开：拖窗口、点窗口都从这里开始。只是一个“该去看看了”的信号，
        // 不看事件的内容。收不到也不要紧，平时半秒一次的对账照样会发现变化，只是慢一点。
        let this = self.clone();
        let block = RcBlock::new(move |_: NonNull<NSEvent>| {
            this.clicks.set(this.clicks.get() + 1);
            this.poke();
        });
        let monitor = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
            NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp,
            &block,
        );
        if monitor.is_none() {
            self.say("Can't install the global mouse monitor: borders will lag slightly behind a window being dragged");
        }
        *self.monitor.borrow_mut() = monitor;
    }

    /// 测试钩子：在池子外面多建几个窗口，模拟“窗口漏了”。
    fn leak(&self, count: usize) {
        let mut leaked = self.leaked.borrow_mut();
        for _ in 0..count {
            leaked.push(Border::new(self.mtm, self.behavior()));
        }
        self.detail(format_args!("leak windows={count}"));
    }
}

/// 现在的钟点（1970 年起的毫秒）。用量里的时刻都是这个钟，和 `Overlay::now` 那个只管先后的不是一回事。
fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

pub fn run(config: Config) -> ExitCode {
    let Some((mtm, app)) = super::start(NSApplicationActivationPolicy::Accessory) else {
        eprintln!("The UI can only start on the main thread");
        return ExitCode::FAILURE;
    };
    let lifetime = config.lifetime;
    let hooks = config.hooks;
    let overlay = Rc::new(Overlay::new(mtm, config));
    overlay.say(format_args!(
        "UI process up: following pid {}; {}",
        overlay.config.pid,
        overlay.look.get()
    ));
    overlay.subscribe();
    // 起来的时候屏幕已经锁着、灭着：通知早就发过了，不会再来，所以直接问一次。
    if let Some(seen) = windows::session() {
        if seen.locked {
            overlay.pause(Reason::Locked);
        }
        if seen.display_asleep {
            overlay.pause(Reason::ScreensOff);
        }
        // 问错了也不会一直停着：之后每隔一阵核对，连着两次说“在前台”就解除。
        if !seen.on_console {
            overlay.pause(Reason::Away);
        }
    }

    if let Some(secs) = lifetime {
        let this = overlay.clone();
        let _ = super::after(secs as f64, move || {
            this.finish("its time limit was reached", 0)
        });
        // 主线程万一卡住，还有另一个线程兜底。
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(secs + 3));
            std::process::exit(0);
        });
    }
    if let Some((at, length)) = hooks.pause {
        let this = overlay.clone();
        let _ = super::after(at as f64 / 1000.0, move || this.pause(Reason::Test));
        let this = overlay.clone();
        let _ = super::after((at + length) as f64 / 1000.0, move || {
            this.resume(Reason::Test)
        });
    }
    if let Some((at, count)) = hooks.leak {
        let this = overlay.clone();
        let _ = super::after(at as f64 / 1000.0, move || this.leak(count));
    }
    overlay.poke();
    app.run();
    ExitCode::SUCCESS
}
