//! 管理界面：一个窗口，左边是 profile 列表，右边是选中那个的详情和操作。界面上的字都是英文。
//!
//! 这里只管“画成什么样、点了什么”。列表里的东西每半秒从磁盘和进程表现读一次；
//! 改外观设置是直接写那个小文件（正在运行的 profile 自己会发现）；
//! 建、删、启动这三件要动副本和进程的事，交给旁边的命令行程序去做，逻辑只有那一份。
//!
//! 详情里的字是自己画的（一个视图）；能点的东西——列表里的每一行、每个色块、开关、按钮——都是真的控件，
//! 所以键盘走得到、读屏念得出。画出来的字另外报给辅助功能一份。窗口大小固定，所以位置都是写死的数；
//! profile 多了，列表自己能滚。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAppearance, NSAppearanceCustomization,
    NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSApplication, NSApplicationActivationPolicy,
    NSBackingStoreType, NSBezierPath, NSButton, NSLineCapStyle, NSLineJoinStyle, NSControlStateValueOn, NSEvent,
    NSEventModifierFlags, NSGraphicsContext, NSMenu, NSMenuItem, NSResponder, NSRunningApplication,
    NSScrollView, NSTextField, NSView, NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

use super::figures::{self, Desk, Figures, Who};
use super::glow::{GlowButton, Kind};
use super::theme::{self, Access, Theme, Weight, middle, rect};
use crate::advise::{self, Pace};
use crate::bundle::Bundle;
use crate::look::{self, Look, PALETTE, Shortcut};
use crate::manager::CLI;
use crate::procs;
use crate::profile::{self, NameError, Places, Profile};
use crate::stats::{self, Owner, Period};
use crate::tools;
use crate::usage::{Usage, Window};
use crate::wrapper;

const WIDTH: f64 = 880.0;
const HEIGHT: f64 = 740.0;
/// 左边列表那一栏的宽度。
const SIDE: f64 = 216.0;
/// 右边详情的左右边界。
const LEFT: f64 = SIDE + 32.0;
const RIGHT: f64 = WIDTH - 32.0;
/// 列表的第一行从哪开始。上面留给标题栏（标题栏是透明的，窗口内容一直铺到顶）和“Profiles”这个小标题。
const ROW_TOP: f64 = 76.0;
const ROW_STEP: f64 = 38.0;
/// 列表到哪为止（下面是版本号）。行多了在这块地方里滚。
const LIST_BOTTOM: f64 = HEIGHT - 44.0;
// 不滚也放得下十行，外加“新建”那一行。
const _: () = assert!(LIST_BOTTOM - (ROW_TOP - 2.0) >= 11.0 * ROW_STEP);
/// 键盘上的上、下方向键。
const KEY_DOWN: u16 = 125;
const KEY_UP: u16 = 126;
const KEY_ESCAPE: u16 = 53;
/// 头：头像、名字、状态，右边是按钮。
const HEAD_Y: f64 = 30.0;
const AVATAR: f64 = 44.0;
const BUTTON: f64 = 32.0;
/// 两张并排的用量卡片。
const USAGE_Y: f64 = 98.0;
const USAGE_H: f64 = 118.0;
const CARD_GAP: f64 = 14.0;
const CARD_RADIUS: f64 = 16.0;
/// 卡片里面四周留多少。
const PAD: f64 = 16.0;
/// 用量底下那一排刻度有多少格。
const TICKS: usize = 30;
/// 换了一个 profile 看的时候，用量的数从零数上去用多久。
const COUNT_SECS: f64 = 0.62;
/// 设置卡片打开以后：一行一行的，行与行之间一道细线；右边是一小块预览。
const SET_Y: f64 = HEAT_Y + FOLD_H;
const SET_STEP: f64 = 44.0;
const SET_LINES: usize = 4;
const SET_H: f64 = 8.0 + SET_STEP * SET_LINES as f64;
/// 各是第几行。
const LINE_COLOR: usize = 0;
const LINE_SHOW: usize = 1;
const LINE_SHORTCUT: usize = 2;
const LINE_FOLDER: usize = 3;
const SET_LABELS: [&str; SET_LINES] = ["Color", "Show", "Shortcut", "Data"];
/// 每行的值从哪开始，行到哪为止（再往右是预览）。
const VALUE: f64 = LEFT + PAD + 74.0;
const PREVIEW_W: f64 = 164.0;
const PREVIEW_H: f64 = 112.0;
const SET_RIGHT: f64 = RIGHT - PAD - PREVIEW_W - 20.0;
const SWATCH: f64 = 18.0;
const SWATCH_STEP: f64 = 28.0;
/// 用量底下：这个账号三十天里用 Claude Code 的情况。四个数，底下每天一根柱子。
const CODE_Y: f64 = USAGE_Y + USAGE_H + CARD_GAP;
const CODE_H: f64 = 190.0;
/// 再往下：星期几的几点钟在用（和打开的设置行一样宽），右边是用得最多的几个模型（和预览对齐）。
const HEAT_Y: f64 = CODE_Y + CODE_H + CARD_GAP;
const HEAT_H: f64 = FOLD_BOTTOM - FOLD_H - CARD_GAP - HEAT_Y;
const HEAT_STEP: f64 = 15.0;
/// 首页上列几个模型。
const TOP_MODELS: usize = 3;
/// 设置：平时收成最底下的一行，点一下往上长开，正好盖住上面那张卡片；再点收回去。
const FOLD_H: f64 = 40.0;
const FOLD_BOTTOM: f64 = HEAT_Y + FOLD_H + SET_H;
/// 长开、收回用多久。
const FOLD_SECS: f64 = theme::MEDIUM;
/// 长到多开，里面的控件才开始显出来。
const FOLD_SHOWS: f64 = 0.6;
// 收着的那一行和最底下“正在做的事”那行字不打架。
const _: () = assert!(FOLD_BOTTOM + 8.0 <= FOOT_Y - 26.0);
/// 这个账号三十天里一次都没用过：两张卡片换成一张矮的，只说这件事；设置紧跟在它底下，往下长开。
const QUIET_H: f64 = 76.0;
const QUIET_Y: f64 = CODE_Y + QUIET_H + CARD_GAP;
/// 首页的数多久重问一次。
const HEAT_SECS: u64 = 60;
/// 小胶囊按钮（Record、Reveal、Delete）的高度。
const PILL: f64 = 24.0;
/// 最底下那一行：左边是版本和大小，右边是删除。
const FOOT_Y: f64 = HEIGHT - 22.0 - PILL;
/// 大小多久重数一次。
const SIZE_SECS: u64 = 120;
/// 多久重读一次磁盘和进程表、看一次交出去的命令做完没有。
const TICK_SECS: f64 = 0.5;

/// 测试用：照着这串步骤自己点，一秒一步，用逗号隔开：
/// `select:<名字>`、`primary`、`border`、`label`、`menu`、`color:<第几个>`、`create:<名字>`、`delete`（连数据一起删，不问）、`wait`（空一步）。
const ENV_SCRIPT: &str = "CLAUDE_PROFILES_MANAGER_SCRIPT";
/// 测试用：过这么多秒自己退出。
const ENV_SECS: &str = "CLAUDE_PROFILES_MANAGER_SECS";

/// 列表里的一个 profile。
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    name: String,
    look: Look,
    running: Option<i32>,
    /// 副本的版本，已经写成给人看的样子。
    version: String,
    folder: PathBuf,
    /// Claude 自己记下的用量，最新的一条。没登录过就没有。
    usage: Option<Usage>,
    /// “占了多少地方、哪天建的”，已经写成给人看的样子。只给选中的那个算。
    size: String,
}

/// 窗口里现在该画的全部东西。
#[derive(Debug, Clone, PartialEq, Default)]
struct Model {
    entries: Vec<Entry>,
    selected: usize,
    /// 正在做的事（“Creating…”），没有就是空的。
    note: String,
    /// 正在等人按下要当快捷键的那组键。
    recording: bool,
    /// 现在是第几分钟。“多久以前”“还有多久”跟着它走：过一分钟就重画一次。
    minute: u64,
    /// 选中的那个 profile 的账号这三十天用 Claude Code 的情况。还没数出来就没有。
    recent: Option<Recent>,
    /// 设置开了多少：0 是收着的一行，1 是全开。
    fold: f64,
}

impl Model {
    /// 数出来了，而且选中的这个账号三十天里一次都没用过。
    fn quiet(&self) -> bool {
        self.recent.as_ref().is_some_and(Recent::quiet)
    }
}

/// 一个账号这三十天里用 Claude Code 的情况。
#[derive(Debug, Clone, PartialEq, Default)]
struct Recent {
    /// 星期几、几点钟，各有多少分钟有会话在手上。
    grid: [[u32; 24]; 7],
    /// 至少有一个会话在手上的分钟数，和其中同时有两个以上的。
    active: u64,
    parallel: u64,
    prompts: u64,
    replies: u64,
    sessions: u64,
    projects: u64,
    output: u64,
    /// 每天写了多少 token，早的在前；头一天是哪天（本地的钟面，秒）。
    days: Vec<u64>,
    first_day: i64,
    /// 用得最多的几个模型，各写了多少 token。
    models: Vec<(String, u64)>,
}

impl Recent {
    fn of(report: &stats::Report) -> Self {
        Self {
            grid: report.heat,
            active: report.active,
            parallel: report.parallel,
            prompts: report.total.prompts,
            replies: report.total.replies,
            sessions: report.total.sessions,
            projects: report.projects.len() as u64,
            output: report.total.tokens.output,
            days: report
                .bars
                .iter()
                .map(|bar| bar.by_owner.iter().map(|sum| sum.tokens.output).sum())
                .collect(),
            first_day: report.bars.first().map_or(0, |bar| bar.local_s),
            models: report
                .models
                .iter()
                .take(TOP_MODELS)
                .map(|(name, sum)| {
                    let name = name.strip_prefix("claude-").unwrap_or(name);
                    (middle(name, 16), sum.tokens.output)
                })
                .collect(),
        }
    }

    /// 一点都没用过。
    fn quiet(&self) -> bool {
        self.active == 0 && self.output == 0
    }

    /// 那四个数：叫什么、多少、底下的小字。
    fn figures(&self) -> [(&'static str, String, String); 4] {
        let share = (self.parallel * 100).checked_div(self.active).unwrap_or(0);
        [
            ("Active time", stats::span(self.active), format!("{share}% in parallel")),
            (
                "Prompts",
                stats::grouped(self.prompts),
                stats::counted(self.replies, "reply", "replies"),
            ),
            (
                "Sessions",
                stats::grouped(self.sessions),
                stats::counted(self.projects, "project", "projects"),
            ),
            ("Output", stats::compact(self.output), "tokens written".to_owned()),
        ]
    }

    /// 柱子底下的三个日子：头一天、中间、最后一天，各在第几根柱子底下。
    fn dates(&self) -> Vec<(usize, String)> {
        let last = self.days.len().saturating_sub(1);
        let mut marks = vec![0, last / 2, last];
        marks.dedup();
        marks
            .into_iter()
            .map(|day| (day, stats::day_text(self.first_day + day as i64 * 86_400)))
            .collect()
    }
}

/// 卡片右上角的那句话。
fn recent_note(recent: Option<&Recent>) -> &'static str {
    match recent {
        None => "reading the local sessions…",
        Some(recent) if recent.quiet() => "no sessions from this account in the last 30 days",
        Some(_) => "last 30 days  ·  this account on this Mac",
    }
}

/// 设置开到 `fold` 的时候，“Settings”那一行在哪。
fn fold_head(fold: f64, quiet: bool) -> NSRect {
    let area = fold_rect(fold, quiet);
    rect(area.origin.x, area.origin.y, area.size.width, FOLD_H)
}

fn code_rect() -> NSRect {
    rect(LEFT, CODE_Y, RIGHT - LEFT, CODE_H)
}

fn heat_rect() -> NSRect {
    rect(LEFT, HEAT_Y, RIGHT - LEFT, HEAT_H)
}

/// 设置那张卡片开到 `fold` 的时候占哪块地方。平时底边不动、往上长（盖住上面那张卡片）；
/// `quiet`（没有数可看）的时候它紧跟在那张矮卡片底下，上沿不动、往下长。
fn fold_rect(fold: f64, quiet: bool) -> NSRect {
    let grown = fold.clamp(0.0, 1.0) * SET_H;
    let top = if quiet {
        QUIET_Y
    } else {
        FOLD_BOTTOM - FOLD_H - grown
    };
    rect(LEFT, top, RIGHT - LEFT, FOLD_H + grown)
}

/// 设置全开的时候，里面那几行从哪开始。
fn set_top(quiet: bool) -> f64 {
    if quiet { QUIET_Y + FOLD_H } else { SET_Y }
}

fn quiet_rect() -> NSRect {
    rect(LEFT, CODE_Y, RIGHT - LEFT, QUIET_H)
}

const QUIET_TEXT: &str = "No Claude Code sessions from this account in the last 30 days.";

/// 设置收着的时候，那一行右边写的：现在是什么颜色、显示哪几样、快捷键是什么。
fn fold_summary(look: &Look) -> String {
    let color = PALETTE
        .iter()
        .find(|(_, color)| *color == look.color)
        .map_or("custom", |(name, _)| name);
    // 颜色的名字是小写的：放在句首，头一个字母大写。
    let mut letters = color.chars();
    let color: String = letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default();
    let shown: Vec<&str> = [(look.border, "Border"), (look.label, "Label"), (look.menu, "Menu bar")]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect();
    let shown = if shown.is_empty() {
        "Nothing shown".to_owned()
    } else {
        shown.join(", ")
    };
    let keys = look
        .shortcut
        .map_or_else(|| "No shortcut".to_owned(), |keys| keys.symbols());
    format!("{color}  ·  {shown}  ·  {keys}")
}

/// 人做了什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Act {
    /// 点了列表里的第几行。
    Row(usize),
    /// 按了上（-1）、下（1）方向键：选上一个、下一个。
    Step(isize),
    /// 点了第几个颜色。
    Color(usize),
    /// 大按钮：启动，或者切到前台。
    Primary,
    Reveal,
    Border,
    Label,
    Menu,
    Delete,
    /// 请选中的那个 profile 的 Claude 退出。
    Quit,
    Create,
    /// 打开统计窗口。
    Stats,
    /// 点了“Settings”那一行：开着就收起来，收着就打开。
    Fold,
    /// 点了快捷键那一行的链接：开始录、取消录，或者清掉已有的。
    Record,
    /// 录的时候按下了一组键。按的是 Esc 就是 `None`：不录了。
    Keys(Option<Shortcut>),
}

/// 第几行在列表（能滚的那块内容）里的位置。
fn row_rect(index: usize) -> NSRect {
    rect(
        8.0,
        2.0 + (index as f64) * ROW_STEP,
        SIDE - 16.0,
        ROW_STEP - 2.0,
    )
}

/// 设置卡片里第几行的上沿。
fn set_y(line: usize, quiet: bool) -> f64 {
    set_top(quiet) + 4.0 + (line as f64) * SET_STEP
}

fn swatch_rect(index: usize, quiet: bool) -> NSRect {
    rect(
        VALUE + (index as f64) * SWATCH_STEP,
        set_y(LINE_COLOR, quiet) + (SET_STEP - SWATCH) / 2.0,
        SWATCH,
        SWATCH,
    )
}

/// 第几张用量卡片。
fn usage_rect(index: usize) -> NSRect {
    let wide = (RIGHT - LEFT - CARD_GAP) / 2.0;
    rect(
        LEFT + (index as f64) * (wide + CARD_GAP),
        USAGE_Y,
        wide,
        USAGE_H,
    )
}

/// 设置卡片右边那块预览。
fn preview_rect(quiet: bool) -> NSRect {
    rect(
        RIGHT - PAD - PREVIEW_W,
        set_top(quiet) + (SET_H - PREVIEW_H) / 2.0,
        PREVIEW_W,
        PREVIEW_H,
    )
}

/// 三个显示开关各在哪：从左数第几个。
fn switch_rect(slot: usize, quiet: bool) -> NSRect {
    let (x, width) = [(0.0, 84.0), (92.0, 78.0), (178.0, 100.0)][slot.min(2)];
    rect(VALUE + x, set_y(LINE_SHOW, quiet) + 7.0, width, 30.0)
}

/// 设置里某一行右边的小胶囊按钮：字有多宽就占多宽，靠着那一行的右边。
fn pill_rect(title: &str, line: usize, quiet: bool) -> NSRect {
    let wide = pill_wide(title);
    rect(
        SET_RIGHT - wide,
        set_y(line, quiet) + (SET_STEP - PILL) / 2.0,
        wide,
        PILL,
    )
}

/// 小胶囊按钮写着这几个字的话有多宽。
fn pill_wide(title: &str) -> f64 {
    theme::measure(title, &theme::font(12.0, Weight::Medium, false))
        .width
        .ceil()
        + 22.0
}

/// 头右边的两个按钮各在哪：大按钮靠右，字多长它多宽；“Quit”挨在它左边。
fn head_frames(title: &str) -> (NSRect, NSRect) {
    let text = theme::measure(title, &theme::font(13.0, Weight::Medium, false)).width;
    // 两边各 14，字和箭头之间 7，箭头 9。
    let wide = (text + 44.0).ceil();
    let y = HEAD_Y + (AVATAR + 4.0 - BUTTON) / 2.0;
    (
        rect(RIGHT - wide, y, wide, BUTTON),
        rect(RIGHT - wide - 8.0 - 58.0, y, 58.0, BUTTON),
    )
}

/// 从第 `selected` 个往上（`step` 为负）或往下走一步，到头就停住。一个都没有就没得选。
fn stepped(selected: usize, step: isize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    Some(selected.saturating_add_signed(step).min(last))
}

/// 状态那一行怎么写。
fn status_text(running: Option<i32>) -> String {
    match running {
        Some(pid) => format!("Running  ·  pid {pid}"),
        None => "Not running".to_owned(),
    }
}

/// 用量那一行右边的字：百分之几，是多久以前的数。
fn usage_text(percent: Option<u8>, usage: Option<Usage>, now_ms: u64) -> String {
    match (percent, usage) {
        (Some(percent), Some(usage)) => {
            format!(
                "{percent}%  ·  as of {}",
                crate::usage::ago(now_ms, usage.at_ms)
            )
        }
        _ => "No data yet".to_owned(),
    }
}

/// 用量卡片上那句“什么时候重置”。不知道就不写。
fn reset_text(window: Window, now_ms: u64) -> String {
    match window {
        Window::Unknown => String::new(),
        Window::Until { at_ms, guessed } => format!(
            "resets in {}{}",
            if guessed { "~" } else { "" },
            crate::usage::left(now_ms, at_ms)
        ),
        Window::Over { next_ms: None } => "reset since".to_owned(),
        Window::Over {
            next_ms: Some(next),
        } => format!(
            "reset since · next in ~{}",
            crate::usage::left(now_ms, next)
        ),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// 快捷键那一行写什么（念给读屏的人听的；画的时候是一颗颗键帽）。
fn shortcut_text(shortcut: Option<Shortcut>, recording: bool) -> String {
    match (recording, shortcut) {
        (true, _) => RECORDING.to_owned(),
        (false, Some(keys)) => format!("{}  ·  brings it to the front", keys.symbols()),
        (false, None) => "None".to_owned(),
    }
}

const RECORDING: &str = "Press a key combination…";

/// 快捷键那一行右边的小按钮叫什么。
fn record_title(shortcut: Option<Shortcut>, recording: bool) -> &'static str {
    match (recording, shortcut) {
        (true, _) => "Cancel",
        (false, Some(_)) => "Clear",
        (false, None) => "Record",
    }
}

/// 一组快捷键拆成一颗颗键帽：修饰键各一颗，剩下的是那个键自己。
fn keycaps(keys: Shortcut) -> Vec<String> {
    let mut caps = Vec::new();
    let mut key = String::new();
    for sign in keys.symbols().chars() {
        if "⌃⌥⇧⌘".contains(sign) {
            caps.push(sign.to_string());
        } else {
            key.push(sign);
        }
    }
    caps.push(key);
    caps
}

/// 一次按键算不算一组快捷键：是哪个键，带着哪几个修饰键。
fn keys_of(code: u16, flags: NSEventModifierFlags) -> Shortcut {
    Shortcut {
        code,
        command: flags.contains(NSEventModifierFlags::Command),
        control: flags.contains(NSEventModifierFlags::Control),
        option: flags.contains(NSEventModifierFlags::Option),
        shift: flags.contains(NSEventModifierFlags::Shift),
    }
}

/// 两张用量卡片各自的标题、百分数，和这一轮什么时候到头。
/// 每个账号有多紧（两个额度里用得多的那个），和余量最多的是第几个。
fn standing(entries: &[Entry]) -> (Vec<Option<u8>>, Option<usize>) {
    let pressures: Vec<Option<u8>> = entries
        .iter()
        .map(|entry| entry.usage.as_ref().and_then(advise::pressure))
        .collect();
    let best = advise::roomiest(&pressures);
    (pressures, best)
}

/// 第 `card` 张用量卡片（0 是五小时的，1 是每周的）照现在的速度会怎样。
fn forecast(entry: &Entry, card: usize) -> Option<Pace> {
    let usage = entry.usage?;
    let (percent, window, span) = if card == 0 {
        (
            usage.five_hour,
            usage.five_hour_window,
            advise::FIVE_HOURS_MS,
        )
    } else {
        (usage.weekly, usage.weekly_window, advise::WEEK_MS)
    };
    advise::pace(percent?, window, span, usage.at_ms)
}

fn pace_text(pace: Option<Pace>) -> String {
    match pace {
        None => String::new(),
        Some(Pace::Ends(percent)) => format!("on pace for {percent}%"),
        Some(Pace::Full { early_ms, .. }) => {
            format!("full ~{} early", crate::usage::left(0, early_ms))
        }
    }
}

fn usage_cards(entry: &Entry) -> [(&'static str, Option<u8>, Window); 2] {
    let usage = entry.usage;
    let window = |pick: fn(Usage) -> Window| usage.map_or(Window::Unknown, pick);
    [
        (
            "5-hour limit",
            usage.and_then(|usage| usage.five_hour),
            window(|usage| usage.five_hour_window),
        ),
        (
            "Weekly limit",
            usage.and_then(|usage| usage.weekly),
            window(|usage| usage.weekly_window),
        ),
    ]
}

/// 百分之这么多，要亮几格刻度。有一点用量就至少亮一格。
fn lit(percent: u8) -> usize {
    let percent = usize::from(percent.min(100));
    ((percent * TICKS + 50) / 100).max(usize::from(percent > 0))
}

/// 最底下那行小字：副本的版本、占了多少地方、哪天建的。
fn footer_text(entry: &Entry) -> String {
    format!("Claude {} · {}", entry.version, entry.size).replace("  ·  ", " · ")
}

const EMPTY_TITLE: &str = "No profiles yet";
const EMPTY_LINES: [&str; 2] = [
    "Make one for each Claude account you use.",
    "Each gets its own sign-in, its own Dock icon and its own window color.",
];

/// 画在窗口里的字，连同各自的位置：读屏的人靠这份才念得到它们。
fn spoken(model: &Model) -> Vec<(String, NSRect)> {
    let mut said = vec![
        (
            "Profiles".to_owned(),
            rect(20.0, ROW_TOP - 30.0, 120.0, 18.0),
        ),
        (
            format!("Version {}", env!("CARGO_PKG_VERSION")),
            rect(20.0, HEIGHT - 32.0, 80.0, 16.0),
        ),
    ];
    let wide = RIGHT - LEFT;
    let note = (!model.note.is_empty())
        .then(|| (model.note.clone(), rect(LEFT, FOOT_Y - 26.0, wide, 18.0)));
    let Some(entry) = model.entries.get(model.selected) else {
        said.push((EMPTY_TITLE.to_owned(), rect(LEFT, 196.0, wide, 30.0)));
        for (index, line) in EMPTY_LINES.iter().enumerate() {
            said.push((
                (*line).to_owned(),
                rect(LEFT, 236.0 + (index as f64) * 21.0, wide, 20.0),
            ));
        }
        said.extend(note);
        return said;
    };
    said.push((
        entry.name.clone(),
        rect(LEFT + 58.0, HEAD_Y - 3.0, wide - 260.0, 30.0),
    ));
    said.push((
        status_text(entry.running).replace("  ·  ", ", "),
        rect(LEFT + 58.0, HEAD_Y + 31.0, 240.0, 20.0),
    ));
    let now = now_ms();
    for (index, (label, percent, window)) in usage_cards(entry).into_iter().enumerate() {
        let mut value = usage_text(percent, entry.usage, now).replace("  ·  ", ", ");
        let reset = reset_text(window, now);
        if percent.is_some() && !reset.is_empty() {
            value = format!("{value}, {reset}");
        }
        let pace = pace_text(forecast(entry, index));
        if !pace.is_empty() {
            value = format!("{value}, {pace}");
        }
        said.push((format!("{label}: {value}"), usage_rect(index)));
    }
    let quiet = model.quiet();
    let recent = model.recent.as_ref().filter(|recent| !recent.quiet());
    if quiet {
        said.push((format!("Claude Code: {QUIET_TEXT}"), quiet_rect()));
    } else {
        said.push((
            match recent {
                Some(recent) => {
                    let said: Vec<String> = recent
                        .figures()
                        .into_iter()
                        .map(|(label, value, extra)| format!("{label} {value}, {extra}"))
                        .collect();
                    format!("Claude Code, last 30 days: {}", said.join("; "))
                }
                None => format!("Claude Code: {}", recent_note(model.recent.as_ref())),
            },
            code_rect(),
        ));
    }
    // 设置全开的时候，底下那张卡片被盖住了：不念。
    if model.fold < 1.0 && !quiet {
        let models: Vec<String> = recent
            .map(|recent| {
                recent
                    .models
                    .iter()
                    .map(|(name, output)| format!("{name} {}", stats::compact(*output)))
                    .collect()
            })
            .unwrap_or_default();
        said.push((
            if models.is_empty() {
                "When you work, by weekday and hour".to_owned()
            } else {
                format!("When you work, by weekday and hour. Top models: {}", models.join(", "))
            },
            heat_rect(),
        ));
    }
    let head = fold_rect(model.fold, quiet);
    if model.fold < 1.0 {
        said.push((
            format!("Settings: {}", fold_summary(&entry.look).replace("  ·  ", ", ")),
            rect(head.origin.x, head.origin.y, head.size.width, FOLD_H),
        ));
    } else {
        let line = |line: usize, width: f64| rect(LEFT + PAD, set_y(line, quiet) + 12.0, width, 20.0);
        said.push(("Settings".to_owned(), rect(LEFT + PAD, head.origin.y + 10.0, 120.0, 20.0)));
        said.push(("Color".to_owned(), line(LINE_COLOR, 70.0)));
        said.push(("Show".to_owned(), line(LINE_SHOW, 70.0)));
        let across = SET_RIGHT - LEFT - PAD;
        said.push((
            format!(
                "Shortcut: {}",
                shortcut_text(entry.look.shortcut, model.recording).replace("  ·  ", ", ")
            ),
            line(LINE_SHORTCUT, across),
        ));
        // 数据目录念全的，不念中间省掉的那种。
        said.push((
            format!("Data folder: {}", entry.folder.display()),
            line(LINE_FOLDER, across),
        ));
    }
    let half = (wide - 160.0) / 2.0;
    said.push((
        format!("Claude: {}", entry.version),
        rect(LEFT, FOOT_Y + 4.0, half, 16.0),
    ));
    said.push((
        format!("Size: {}", entry.size.replace("  ·  ", ", ")),
        rect(LEFT + half, FOOT_Y + 4.0, half, 16.0),
    ));
    said.extend(note);
    said
}

/// 路径里的家目录写成 `~`。
fn homely(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// 名字不能用的原因，英文。
fn name_problem(error: NameError) -> String {
    match error {
        NameError::Empty => "Type a name first.".to_owned(),
        NameError::TooLong => "That name is too long.".to_owned(),
        NameError::BadChar(c) => format!("A name can't contain {c:?}."),
        NameError::BadEdge => {
            "A name can't start with a dot or a space, or end with a space.".to_owned()
        }
        NameError::Reserved => {
            "“Claude” is taken by the original app. Pick another name.".to_owned()
        }
    }
}

/// 副本的版本怎么写。原版更新了的话，说明重开之后会变成哪个。
fn version_text(copy: &Bundle, original: &Bundle) -> String {
    match (copy, original) {
        (Bundle::Present(copy), Bundle::Present(original)) if copy < original => {
            format!("{copy} → {original} on next open")
        }
        (Bundle::Present(copy), _) => copy.to_string(),
        (Bundle::Missing, _) => "not cloned yet".to_owned(),
        (Bundle::Unreadable, _) => "Unknown".to_owned(),
    }
}

/// 现读一遍：有哪些 profile、各自什么样、在不在运行。
fn read_entries(places: &Places) -> Vec<Entry> {
    let running = procs::claude_mains();
    let original = Bundle::read(&places.original);
    let now = now_ms();
    wrapper::names(places)
        .into_iter()
        .filter_map(|name| {
            let profile = Profile::new(&places.root, &name).ok()?;
            let folder = profile.data_dir();
            Some(Entry {
                look: look::load(&profile),
                running: running
                    .iter()
                    .find(|main| main.uses(&folder))
                    .map(|main| main.pid),
                version: version_text(&Bundle::read(&profile.copy_path()), &original),
                usage: crate::usage::read(&folder, now),
                size: String::new(),
                folder,
                name,
            })
        })
        .collect()
}

/// 数完了的一条：哪个 profile、多少字节。
type Counted = (String, u64);

/// 一个数据目录的大小：数出来没有、是不是正在数、上次是什么时候开始数的。
struct Sized {
    bytes: Option<u64>,
    counting: bool,
    asked: Option<Instant>,
}

impl Sized {
    fn new() -> Self {
        Self {
            bytes: None,
            counting: false,
            asked: None,
        }
    }
}

/// 人做了什么要告诉谁。窗口和控件先建，管它们的那个对象后建，所以先留一个空位。
type Slot = Rc<RefCell<Option<Rc<Manager>>>>;

fn send(slot: &Slot, act: Act) {
    // 先把它拿出来再调：处理的过程中可能又要用到这个空位。
    let manager = slot.borrow().clone();
    if let Some(manager) = manager {
        manager.act(act);
    }
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只是把坐标原点放到左上角，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = FlippedIvars]
    struct Flipped;

    impl Flipped {
        // 选中的那一行底下垫的那块底色画在这里，不画在行上：换一行选的时候它是滑过去的。
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            let ivars = self.ivars();
            if !ivars.shown.get() {
                return;
            }
            let mut slab = row_rect(0);
            slab.origin.y = ivars.mark.value();
            Theme::of(self).selected().setFill();
            theme::rounded(slab, slab.size.height / 2.0).fill();
        }

        // 列表从上往下排，滚动视图也就从顶上开始显示。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

/// 选中的底色滑到新的一行用多久。
const MARK_SECS: f64 = theme::MEDIUM;

struct FlippedIvars {
    /// 选中的底色现在的上沿。
    mark: theme::Tween,
    /// 有没有选中的行。
    shown: Cell<bool>,
    ticking: Cell<bool>,
}

impl Flipped {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(FlippedIvars {
            mark: theme::Tween::new(0.0, MARK_SECS),
            shown: Cell::new(false),
            ticking: Cell::new(false),
        });
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 选中的是第几行。头一回直接到位，之后换了就滑过去。
    fn select(&self, index: Option<usize>) {
        let ivars = self.ivars();
        let Some(index) = index else {
            if ivars.shown.replace(false) {
                self.setNeedsDisplay(true);
            }
            return;
        };
        let y = row_rect(index).origin.y;
        if !ivars.shown.replace(true) {
            ivars.mark.snap(y);
            self.setNeedsDisplay(true);
        } else if ivars.mark.aim(y, Access::now().still) {
            self.setNeedsDisplay(true);
            if !ivars.ticking.replace(true) {
                self.tick();
            }
        }
    }

    fn tick(&self) {
        self.setNeedsDisplay(true);
        if !self.ivars().mark.moving() {
            self.ivars().ticking.set(false);
            return;
        }
        let me = objc2::Message::retain(self);
        let _ = super::after(1.0 / 60.0, move || me.tick());
    }
}

struct CanvasIvars {
    model: RefCell<Model>,
    slot: Slot,
    /// 换了一个 profile 看：用量的数从零数上去，刻度一格一格亮起来。
    count: theme::Pulse,
    ticking: Cell<bool>,
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只多了画图和收鼠标点击的方法，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CanvasIvars]
    struct Canvas;

    impl Canvas {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            self.draw();
        }

        // 原点在左上角、y 往下长：从上往下排东西好算。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        // 键盘焦点平时就在它身上：上、下方向键换选中的 profile。
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 焦点在列表的某一行上时，那一行不认识的键也会顺着传到这里。
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if self.capture(event) {
                return;
            }
            let step = match event.keyCode() {
                KEY_UP => -1,
                KEY_DOWN => 1,
                // SAFETY: 转给父类的同名方法，参数是同一个事件对象。
                _ => return unsafe { msg_send![super(self), keyDown: event] },
            };
            send(&self.ivars().slot, Act::Step(step));
        }

        // 带 ⌘ 的组合键先走这条路（去找菜单里对得上的那一项）。录的时候在这儿截下来，
        // 不然想录 ⌘N 就成了新建 profile。
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            // SAFETY: 转给父类的同名方法，参数是同一个事件对象。
            self.capture(event) || unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

impl Canvas {
    fn new(mtm: MainThreadMarker, slot: Slot) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CanvasIvars {
            model: RefCell::new(Model::default()),
            slot,
            count: theme::Pulse::new(COUNT_SECS),
            ticking: Cell::new(false),
        });
        let frame = rect(0.0, 0.0, WIDTH, HEIGHT);
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }

    /// 正在录快捷键的话，这次按键归它：Esc 是不录了，能用的一组键就交上去，
    /// 不能用的（光一个字母、不认识的键）当没按，接着等。不在录就不管，返回 `false`。
    fn capture(&self, event: &NSEvent) -> bool {
        if !self.ivars().model.borrow().recording {
            return false;
        }
        let keys = keys_of(event.keyCode(), event.modifierFlags());
        if keys.code == KEY_ESCAPE {
            send(&self.ivars().slot, Act::Keys(None));
        } else if keys.usable() {
            send(&self.ivars().slot, Act::Keys(Some(keys)));
        }
        true
    }

    /// 设置开了多少。别的不动。
    fn fold(&self, fold: f64) {
        let mut model = self.ivars().model.borrow_mut();
        if model.fold != fold {
            model.fold = fold;
            self.setNeedsDisplay(true);
        }
    }

    /// 换成新的内容。没变就不重画。
    fn show(&self, model: Model) {
        let ivars = self.ivars();
        if *ivars.model.borrow() == model {
            return;
        }
        // 画出来的字另外报给辅助功能一份，排在真的控件后面。
        super::ax::describe(self, &spoken(&model), true);
        let named = |model: &Model| {
            model
                .entries
                .get(model.selected)
                .map(|entry| entry.name.clone())
        };
        let before = named(&ivars.model.borrow());
        // 头一回显示直接到位；之后换了一个看，用量才数上去。
        let switched = before.is_some() && before != named(&model);
        *ivars.model.borrow_mut() = model;
        self.setNeedsDisplay(true);
        if switched && !Access::now().still {
            ivars.count.start();
            if !ivars.ticking.replace(true) {
                self.tick();
            }
        }
    }

    fn tick(&self) {
        self.setNeedsDisplay(true);
        if !self.ivars().count.active() {
            self.ivars().ticking.set(false);
            return;
        }
        let me = objc2::Message::retain(self);
        let _ = super::after(1.0 / 60.0, move || me.tick());
    }

    fn draw(&self) {
        let ivars = self.ivars();
        let model = ivars.model.borrow();
        let theme = Theme::of(self);
        let body = |size: f64, weight: Weight| theme::font(size, weight, false);

        theme.surface().setFill();
        NSBezierPath::fillRect(rect(SIDE, 0.0, WIDTH - SIDE, HEIGHT));
        theme.sidebar().setFill();
        NSBezierPath::fillRect(rect(0.0, 0.0, SIDE, HEIGHT));
        theme.hairline().setFill();
        NSBezierPath::fillRect(rect(SIDE, 0.0, 1.0, HEIGHT));

        // 侧栏：小标题前面是标志，最底下是版本号和新建的快捷键。
        let faint = theme.tertiary();
        theme::mark(
            rect(17.0, ROW_TOP - 31.0, 18.0, 18.0),
            &faint,
            &faint.colorWithAlphaComponent(0.55),
            true,
        );
        theme::write(
            "Profiles",
            40.0,
            ROW_TOP - 30.0,
            &body(12.0, Weight::Medium),
            &faint,
        );
        let small = theme::mono(11.0, Weight::Regular);
        theme::write(
            &format!("v{}", env!("CARGO_PKG_VERSION")),
            20.0,
            HEIGHT - 31.0,
            &small,
            &faint,
        );

        let Some(entry) = model.entries.get(model.selected) else {
            theme::avatar(rect(LEFT, 136.0, AVATAR, AVATAR), theme::ACCENT, "");
            theme::write_tracked(
                EMPTY_TITLE,
                LEFT,
                196.0,
                &body(24.0, Weight::Semibold),
                &theme.text(),
                -0.72,
            );
            for (index, text) in EMPTY_LINES.iter().enumerate() {
                theme::write(
                    text,
                    LEFT,
                    236.0 + (index as f64) * 21.0,
                    &body(13.0, Weight::Regular),
                    &theme.secondary(),
                );
            }
            theme::write(
                &model.note,
                LEFT,
                FOOT_Y - 26.0,
                &body(12.0, Weight::Regular),
                &theme.secondary(),
            );
            return;
        };

        // 头：头像、名字，底下一颗小标签说在不在运行。
        theme::avatar(
            rect(LEFT, HEAD_Y + 2.0, AVATAR, AVATAR),
            entry.look.color,
            &entry.name,
        );
        theme::write_tracked(
            &middle(&entry.name, 22),
            LEFT + 58.0,
            HEAD_Y - 3.0,
            &body(24.0, Weight::Semibold),
            &theme.text(),
            -0.72,
        );
        let live = theme.tone(theme::LIVE);
        let (word, lead, ink) = match entry.running {
            Some(_) => ("Running", 19.0, live.clone()),
            None => ("Not running", 9.0, theme.secondary()),
        };
        let tag_font = body(11.5, Weight::Medium);
        let size = theme::measure(word, &tag_font);
        let tag = rect(
            LEFT + 58.0,
            HEAD_Y + 31.0,
            lead + size.width.ceil() + 9.0,
            20.0,
        );
        if entry.running.is_some() {
            theme::solid(theme::LIVE, 0.14).setFill();
        } else {
            theme.control().setFill();
        }
        theme::rounded(tag, 10.0).fill();
        theme::write(
            word,
            tag.origin.x + lead,
            tag.origin.y + (tag.size.height - size.height) / 2.0,
            &tag_font,
            &ink,
        );
        if let Some(pid) = entry.running {
            live.setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(
                tag.origin.x + 8.0,
                tag.origin.y + 7.0,
                6.0,
                6.0,
            ))
            .fill();
            theme::write(
                &format!("pid {pid}"),
                tag.origin.x + tag.size.width + 9.0,
                tag.origin.y + 3.0,
                &theme::mono(11.0, Weight::Regular),
                &faint,
            );
        }

        // 余量最多的那个账号：状态后面多一个小标签。
        if standing(&model.entries).1 == Some(model.selected) {
            let word = "Most headroom";
            let size = theme::measure(word, &tag_font);
            let after = match entry.running {
                Some(pid) => {
                    let pid = format!("pid {pid}");
                    9.0 + theme::measure(&pid, &theme::mono(11.0, Weight::Regular)).width + 10.0
                }
                None => 8.0,
            };
            let chip = rect(
                tag.origin.x + tag.size.width + after,
                tag.origin.y,
                size.width.ceil() + 18.0,
                20.0,
            );
            theme.control().setFill();
            theme::rounded(chip, 10.0).fill();
            theme::write(
                word,
                chip.origin.x + 9.0,
                chip.origin.y + (chip.size.height - size.height) / 2.0,
                &tag_font,
                &theme.text(),
            );
        }

        // 用量：两张卡片，大号的数，底下一排刻度。
        let grow = ivars.count.progress().unwrap_or(1.0);
        let now = now_ms();
        for (index, (label, percent, window)) in usage_cards(entry).into_iter().enumerate() {
            let age = match (percent, entry.usage) {
                (Some(_), Some(usage)) => crate::usage::ago(now, usage.at_ms),
                _ => String::new(),
            };
            let reset = reset_text(window, now);
            let pace = forecast(entry, index);
            draw_usage(
                &theme,
                usage_rect(index),
                label,
                percent,
                [&age, &reset, &pace_text(pace)],
                pace,
                grow,
            );
        }

        // 设置：一行一行的，行与行之间一道细线。色块、开关、小按钮是真的控件，盖在上面。
        let quiet = model.quiet();
        draw_recent(&theme, model.recent.as_ref(), entry.look.color, model.fold < 1.0);
        let fold = model.fold.clamp(0.0, 1.0);
        let area = fold_rect(fold, quiet);
        card(&theme, area);
        // 那一行：一个尖角（开了就朝下）、“Settings”，收着的时候右边写着现在设的是什么。
        let turn = fold * std::f64::consts::FRAC_PI_2;
        let (cx, cy) = (LEFT + PAD + 4.0, area.origin.y + FOLD_H / 2.0);
        let arrow = NSBezierPath::bezierPath();
        for (index, (x, y)) in [(-2.0, -4.5), (2.5, 0.0), (-2.0, 4.5)].into_iter().enumerate() {
            let at = NSPoint::new(
                cx + x * turn.cos() - y * turn.sin(),
                cy + x * turn.sin() + y * turn.cos(),
            );
            if index == 0 {
                arrow.moveToPoint(at);
            } else {
                arrow.lineToPoint(at);
            }
        }
        arrow.setLineWidth(1.5);
        arrow.setLineCapStyle(NSLineCapStyle::Round);
        arrow.setLineJoinStyle(NSLineJoinStyle::Round);
        theme.secondary().setStroke();
        arrow.stroke();
        theme::write(
            "Settings",
            LEFT + PAD + 18.0,
            area.origin.y + (FOLD_H - 16.0) / 2.0,
            &body(12.0, Weight::Medium),
            &theme.secondary(),
        );
        if fold < 1.0 {
            let summary = fold_summary(&entry.look);
            let small = body(11.5, Weight::Regular);
            let right = RIGHT - PAD;
            let y = area.origin.y + (FOLD_H - 15.0) / 2.0;
            let fade = 1.0 - fold;
            figures::write_right(
                &summary,
                right,
                y,
                &small,
                &theme.tertiary().colorWithAlphaComponent(fade),
            );
            let wide = theme::measure(&summary, &small).width;
            theme.tone(entry.look.color).colorWithAlphaComponent(fade).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(right - wide - 15.0, y + 4.0, 8.0, 8.0))
                .fill();
        }
        // 底下的几行只画露出来的那一截：卡片往上长，它们一行一行露出来。
        let context = NSGraphicsContext::currentContext();
        if let Some(context) = &context {
            context.saveGraphicsState();
        }
        NSBezierPath::clipRect(rect(
            LEFT,
            area.origin.y + FOLD_H,
            RIGHT - LEFT,
            area.size.height - FOLD_H,
        ));
        theme.hairline().setFill();
        for line in 0..SET_LINES {
            NSBezierPath::fillRect(rect(LEFT + PAD, set_y(line, quiet), SET_RIGHT - LEFT - PAD, 1.0));
        }
        let plain = body(13.0, Weight::Regular);
        for (line, label) in SET_LABELS.iter().enumerate() {
            theme::write(
                label,
                LEFT + PAD,
                set_y(line, quiet) + 13.5,
                &plain,
                &theme.secondary(),
            );
        }
        let y = set_y(LINE_SHORTCUT, quiet);
        match (model.recording, entry.look.shortcut) {
            (true, _) => theme::write(RECORDING, VALUE, y + 13.5, &plain, &theme.secondary()),
            (false, None) => theme::write("None", VALUE, y + 13.5, &plain, &faint),
            (false, Some(keys)) => {
                // 一颗颗扁平的键帽。
                let mono = theme::mono(12.0, Weight::Medium);
                let mut x = VALUE;
                for cap in keycaps(keys) {
                    let wide = (theme::measure(&cap, &mono).width.ceil() + 12.0).max(22.0);
                    let key = rect(x, y + (SET_STEP - 22.0) / 2.0, wide, 22.0);
                    theme.control().setFill();
                    theme::rounded(key, 6.0).fill();
                    let rim = theme::rounded(theme::inset(key, 0.5), 5.5);
                    rim.setLineWidth(1.0);
                    theme.edge().setStroke();
                    rim.stroke();
                    theme::write_centered(&cap, key, &mono, &theme.text());
                    x += wide + 4.0;
                }
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        theme::write(
            &middle(&homely(&entry.folder, home.as_deref()), 30),
            VALUE,
            set_y(LINE_FOLDER, quiet) + 14.5,
            &theme::mono(12.0, Weight::Regular),
            &theme.text(),
        );
        draw_preview(&theme, preview_rect(quiet), entry);

        if let Some(context) = &context {
            context.restoreGraphicsState();
        }

        // 最底下：小字，和正在做的事。
        theme::write(
            &footer_text(entry),
            LEFT,
            FOOT_Y + 5.0,
            &theme::mono(11.0, Weight::Regular),
            &faint,
        );
        theme::write(
            &model.note,
            LEFT,
            FOOT_Y - 26.0,
            &body(12.0, Weight::Regular),
            &theme.secondary(),
        );
    }
}

/// 用量底下的两张卡片：这个账号三十天里用 Claude Code 的情况。柱子和格子用这个 profile 自己的颜色。
/// `heat` 为假时不画第二张（设置全开的时候它被盖住了）。
fn draw_recent(theme: &Theme, recent: Option<&Recent>, color: look::Color, heat: bool) {
    let body = |size: f64, weight: Weight| theme::font(size, weight, false);
    let faint = theme.tertiary();
    let empty = Recent::default();
    let quiet = recent.is_none_or(Recent::quiet);
    let shown = recent.unwrap_or(&empty);
    // 数出来了、确实一次都没用过：一张矮卡片说这件事，别摆一排空的数和空的格子。
    if recent.is_some() && quiet {
        let area = quiet_rect();
        card(theme, area);
        figures::heading(theme, area, "Claude Code", "");
        theme::write(
            QUIET_TEXT,
            LEFT + PAD,
            CODE_Y + 42.0,
            &body(13.0, Weight::Regular),
            &theme.secondary(),
        );
        return;
    }

    // 四个数排成一行，底下每天一根柱子。
    let area = code_rect();
    card(theme, area);
    figures::heading(theme, area, "Claude Code", recent_note(recent));
    let inner = area.size.width - 2.0 * PAD;
    let column = inner / 4.0;
    for (index, (label, value, extra)) in shown.figures().into_iter().enumerate() {
        let x = LEFT + PAD + (index as f64) * column;
        theme::write(label, x, CODE_Y + 44.0, &body(11.0, Weight::Regular), &faint);
        theme::write(
            if quiet { "–" } else { &value },
            x,
            CODE_Y + 59.0,
            &theme::digits(20.0, Weight::Medium),
            &*if quiet { theme.tertiary() } else { theme.text() },
        );
        if !quiet {
            theme::write(&extra, x, CODE_Y + 86.0, &body(11.0, Weight::Regular), &faint);
        }
    }
    let (base, tall) = (CODE_Y + 160.0, 44.0);
    let count = shown.days.len().max(30);
    let step = inner / count as f64;
    let wide = (step - 5.0).clamp(2.0, 14.0);
    let most = shown.days.iter().copied().max().unwrap_or(0).max(1);
    for index in 0..count {
        let x = LEFT + PAD + (index as f64) * step + (step - wide) / 2.0;
        match shown.days.get(index).copied().filter(|output| *output > 0) {
            Some(output) => {
                let high = (tall * output as f64 / most as f64).max(3.0);
                theme.tone(color).setFill();
                theme::rounded(rect(x, base - high, wide, high), 2.0).fill();
            }
            // 没用的日子留一个小点：看得出那天在，只是空的。
            None => {
                theme.track().setFill();
                theme::rounded(rect(x, base - 2.0, wide, 2.0), 1.0).fill();
            }
        }
    }
    let small = theme::digits(10.5, Weight::Regular);
    let dates = shown.dates();
    for (place, (day, text)) in dates.iter().enumerate() {
        if quiet {
            break;
        }
        let middle = LEFT + PAD + (*day as f64 + 0.5) * step;
        let size = theme::measure(text, &small).width;
        // 头一个靠左、最后一个靠右、中间的居中：两头不伸到卡片外面去。
        let x = if place == 0 {
            LEFT + PAD
        } else if place + 1 == dates.len() {
            RIGHT - PAD - size
        } else {
            middle - size / 2.0
        };
        theme::write(text, x, base + 6.0, &small, &faint);
    }

    if !heat {
        return;
    }
    // 什么时候在用：格子和打开的设置行一样宽，右边的模型和预览对齐。
    let area = heat_rect();
    card(theme, area);
    figures::heading(theme, area, "When you work", "");
    let top = HEAT_Y + 44.0;
    let step_x = (SET_RIGHT - LEFT - PAD - 38.0) / 24.0;
    figures::heat_grid(theme, color, &shown.grid, LEFT + PAD, top, step_x, HEAT_STEP);
    let x = preview_rect(false).origin.x;
    theme::write(
        "Top models",
        x,
        HEAT_Y + 14.0,
        &body(12.0, Weight::Medium),
        &theme.secondary(),
    );
    if shown.models.is_empty() {
        theme::write("–", x, top, &body(12.0, Weight::Regular), &faint);
    }
    let most = shown.models.iter().map(|(_, output)| *output).max().unwrap_or(0).max(1);
    for (index, (name, output)) in shown.models.iter().enumerate() {
        let y = top - 2.0 + (index as f64) * 35.0;
        theme::write(name, x, y, &body(12.0, Weight::Regular), &theme.text());
        figures::write_right(
            &stats::compact(*output),
            RIGHT - PAD,
            y,
            &theme::digits(12.0, Weight::Regular),
            &theme.secondary(),
        );
        let track = rect(x, y + 21.0, PREVIEW_W, 3.0);
        theme.track().setFill();
        theme::rounded(track, 1.5).fill();
        let part = (PREVIEW_W * *output as f64 / most as f64).max(3.0);
        theme.tone(color).setFill();
        theme::rounded(rect(x, y + 21.0, part, 3.0), 1.5).fill();
    }
}

/// 一张卡片的底：比窗口亮一点的面，一圈细边，底下一点点影子。
pub(super) fn card(theme: &Theme, area: NSRect) {
    let path = theme::rounded(area, CARD_RADIUS);
    theme::with_shadow(0.2, 2.0, 1.0, || {
        theme.card().setFill();
        path.fill();
    });
    let rim = theme::rounded(theme::inset(area, 0.5), CARD_RADIUS - 0.5);
    rim.setLineWidth(1.0);
    theme.hairline().setStroke();
    rim.stroke();
}

/// 一张用量卡片。`grow` 是数上去的进度（0 到 1），不在数就是 1。
fn draw_usage(
    theme: &Theme,
    area: NSRect,
    label: &str,
    percent: Option<u8>,
    [age, reset, ahead]: [&str; 3],
    pace: Option<Pace>,
    grow: f64,
) {
    card(theme, area);
    let (x, y) = (area.origin.x + PAD, area.origin.y);
    let wide = area.size.width - 2.0 * PAD;
    theme::write(
        label,
        x,
        y + 13.0,
        &theme::font(12.0, Weight::Medium, false),
        &theme.secondary(),
    );
    let small = theme::font(11.5, Weight::Regular, false);
    theme::write(
        age,
        x + wide - theme::measure(age, &small).width,
        y + 13.5,
        &small,
        &theme.tertiary(),
    );
    // 快用完了：数和刻度都变成提醒的颜色。
    let ink = if percent.is_some_and(|percent| percent >= 90) {
        theme.tone(theme::WARN)
    } else {
        theme.text()
    };
    match percent {
        Some(percent) => {
            let eased = 1.0 - (1.0 - grow).powi(3);
            let shown = format!("{:.0}", f64::from(percent) * eased);
            let (kern, big) = (-1.36, theme::digits(34.0, Weight::Semibold));
            theme::write_tracked(&shown, x - 1.0, y + 33.0, &big, &ink, kern);
            let unit = theme::font(15.0, Weight::Medium, false);
            let across = theme::measure(&shown, &big).width + kern * (shown.len() as f64);
            theme::write(
                "%",
                x + across + 3.0,
                y + 33.0 + big.ascender() - unit.ascender(),
                &unit,
                &theme.secondary(),
            );
            // 什么时候重置：靠右，和大号的数落在同一条基线上。
            let note = theme::font(12.0, Weight::Regular, false);
            theme::write(
                reset,
                x + wide - theme::measure(reset, &note).width,
                y + 33.0 + big.ascender() - note.ascender(),
                &note,
                &theme.secondary(),
            );
            // 照现在的速度会怎样：在它上面一行。撑不到重置的话用提醒的颜色。
            let early = matches!(pace, Some(Pace::Full { .. }));
            theme::write(
                ahead,
                x + wide - theme::measure(ahead, &note).width,
                y + 33.0 + big.ascender() - note.ascender() - 17.0,
                &note,
                &*if early {
                    theme.tone(theme::WARN)
                } else {
                    theme.tertiary()
                },
            );
        }
        None => theme::write(
            "No data yet",
            x,
            y + 46.0,
            &theme::font(13.0, Weight::Regular, false),
            &theme.tertiary(),
        ),
    }
    let gap = 3.0;
    let tick = (wide - gap * ((TICKS - 1) as f64)) / (TICKS as f64);
    let (high, base) = (14.0, y + area.size.height - PAD - 14.0);
    let lit = percent.map_or(0, lit);
    // 照现在的速度到重置时会用到哪：从亮着的格子往后，淡淡地再亮几格。
    let (reach, warn) = match pace {
        Some(Pace::Ends(percent)) => (self::lit(percent), false),
        Some(Pace::Full { .. }) => (TICKS, true),
        None => (0, false),
    };
    for index in 0..TICKS {
        let left = x + (index as f64) * (tick + gap);
        theme.track().setFill();
        theme::rounded(rect(left, base, tick, high), 1.5).fill();
        if index >= lit {
            if index < reach && grow >= 1.0 {
                let ghost = if warn {
                    theme.tone(theme::WARN)
                } else {
                    theme.text()
                };
                ghost.colorWithAlphaComponent(0.22).setFill();
                theme::rounded(rect(left, base, tick, high), 1.5).fill();
            }
            continue;
        }
        // 亮着的格子一格接一格地长出来，每格比前一格晚一点。
        let t = ((grow * COUNT_SECS - (index as f64) * 0.012) / theme::FAST).clamp(0.0, 1.0);
        let rise = high * (1.0 - (1.0 - t).powi(3));
        if rise > 0.5 {
            ink.setFill();
            theme::rounded(rect(left, base + high - rise, tick, rise), 1.5).fill();
        }
    }
}

/// 设置卡片右边的预览：一小条菜单栏、一个小窗口，照着现在的颜色和三个开关画。
fn draw_preview(theme: &Theme, area: NSRect, entry: &Entry) {
    let look = &entry.look;
    let tint = theme::solid(look.color, 1.0);
    let well = theme::rounded(area, 10.0);
    theme.well().setFill();
    well.fill();
    let (x, y, right) = (
        area.origin.x,
        area.origin.y,
        area.origin.x + area.size.width,
    );
    // 菜单栏那一条贴着顶，圆角跟着这块预览走。
    let context = NSGraphicsContext::currentContext();
    if let Some(context) = &context {
        context.saveGraphicsState();
    }
    well.addClip();
    theme.control().setFill();
    NSBezierPath::fillRect(rect(x, y, area.size.width, 17.0));
    theme.tertiary().colorWithAlphaComponent(0.45).setFill();
    for index in 0..3 {
        let dot = rect(right - 46.0 - f64::from(index) * 10.0, y + 6.0, 5.0, 5.0);
        NSBezierPath::bezierPathWithOvalInRect(dot).fill();
    }
    if look.menu {
        // 菜单栏图标不上色，和系统的图标一个颜色：一个描边的小圆角框。
        let icon = theme::rounded(rect(right - 30.5, y + 4.5, 11.0, 8.0), 2.5);
        icon.setLineWidth(1.2);
        theme.secondary().setStroke();
        icon.stroke();
    }
    if let Some(context) = &context {
        context.restoreGraphicsState();
    }
    let rim = theme::rounded(theme::inset(area, 0.5), 9.5);
    rim.setLineWidth(1.0);
    theme.hairline().setStroke();
    rim.stroke();

    // 小窗口：边框、名字标签开着才有。
    let window = rect(x + 22.0, y + 36.0, area.size.width - 44.0, 60.0);
    theme.card().setFill();
    theme::rounded(window, 6.0).fill();
    let edge = theme::rounded(theme::inset(window, 0.5), 5.5);
    edge.setLineWidth(1.0);
    theme.edge().setStroke();
    edge.stroke();
    theme.tertiary().colorWithAlphaComponent(0.6).setFill();
    for index in 0..3 {
        let dot = rect(
            window.origin.x + 8.0 + f64::from(index) * 7.0,
            window.origin.y + 8.0,
            4.0,
            4.0,
        );
        NSBezierPath::bezierPathWithOvalInRect(dot).fill();
    }
    theme.control().setFill();
    for (index, wide) in [58.0, 82.0, 44.0].into_iter().enumerate() {
        let bar = rect(
            window.origin.x + 12.0,
            window.origin.y + 24.0 + (index as f64) * 10.0,
            wide,
            5.0,
        );
        theme::rounded(bar, 2.5).fill();
    }
    if look.border {
        let frame = theme::rounded(theme::inset(window, 1.0), 5.0);
        frame.setLineWidth(2.0);
        tint.setStroke();
        frame.stroke();
    }
    if look.label {
        let font = theme::font(8.0, Weight::Semibold, false);
        let name = middle(&entry.name, 12);
        let wide = theme::measure(&name, &font).width.ceil() + 12.0;
        let tag = rect(
            window.origin.x + (window.size.width - wide) / 2.0,
            window.origin.y - 6.0,
            wide,
            12.0,
        );
        tint.setFill();
        theme::rounded(tag, 6.0).fill();
        let ink = theme::ink_on(look.color);
        theme::write_centered(&name, tag, &font, &ink);
    }
}

struct HandlerIvars {
    slot: Slot,
}

define_class!(
    // SAFETY: NSObject 可以被子类化；这个类只多了几个方法，不实现 `Drop`。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = HandlerIvars]
    struct Handler;

    impl Handler {
        #[unsafe(method(primary:))]
        fn primary(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Primary);
        }

        #[unsafe(method(record:))]
        fn record(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Record);
        }

        #[unsafe(method(reveal:))]
        fn reveal(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Reveal);
        }

        #[unsafe(method(border:))]
        fn border(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Border);
        }

        #[unsafe(method(label:))]
        fn label(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Label);
        }

        #[unsafe(method(menu:))]
        fn menu(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Menu);
        }

        #[unsafe(method(remove:))]
        fn remove(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Delete);
        }

        #[unsafe(method(create:))]
        fn create(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Create);
        }

        #[unsafe(method(fold:))]
        fn fold(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Fold);
        }

        #[unsafe(method(stats:))]
        fn stats(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Stats);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            send(&self.ivars().slot, Act::Quit);
        }

        // 列表里的行和色块：是第几个，记在控件的 tag 里。
        #[unsafe(method(row:))]
        fn row(&self, sender: Option<&AnyObject>) {
            if let Some(index) = tag_of(sender) {
                send(&self.ivars().slot, Act::Row(index));
            }
        }

        #[unsafe(method(color:))]
        fn color(&self, sender: Option<&AnyObject>) {
            if let Some(index) = tag_of(sender) {
                send(&self.ivars().slot, Act::Color(index));
            }
        }
    }
);

/// 发动作的那个控件的 tag。
fn tag_of(sender: Option<&AnyObject>) -> Option<usize> {
    let control = sender?.downcast_ref::<NSButton>()?;
    usize::try_from(control.tag()).ok()
}

impl Handler {
    fn new(mtm: MainThreadMarker, slot: Slot) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(HandlerIvars { slot });
        // SAFETY: `init` 是 NSObject 的指定初始化方法。
        unsafe { msg_send![super(this), init] }
    }
}

/// 交给命令行去做、还没做完的一件事。
struct Job {
    child: Child,
    /// 做的是什么，出错时写在提示框的标题里。
    what: String,
    /// 命令行说的话记在这个文件里。
    output: PathBuf,
    /// 做成之后选中哪个 profile。
    select: Option<String>,
}

struct Manager {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    window: Retained<NSWindow>,
    canvas: Retained<Canvas>,
    /// 控件的动作发给它。留着它，它才活着。
    handler: Retained<Handler>,
    /// 列表那块能滚的地方，和滚在里面的内容。
    scroll: Retained<NSScrollView>,
    list: Retained<Flipped>,
    /// 列表里现有的行，一个 profile 一个。
    rows: RefCell<Vec<Retained<GlowButton>>>,
    swatches: Vec<Retained<GlowButton>>,
    /// 菜单栏“Profile”菜单里的三项：没有选中的 profile 时是灰的。
    items: Vec<Retained<NSMenuItem>>,
    /// 上次把列表滚到了谁那里。选中的换了人才再滚，免得和用户自己滚的打架。
    shown: RefCell<Option<String>>,
    primary: Retained<GlowButton>,
    reveal: Retained<GlowButton>,
    record: Retained<GlowButton>,
    /// 正在等人按下要当快捷键的那组键。
    recording: Cell<bool>,
    border: Retained<GlowButton>,
    label: Retained<GlowButton>,
    menu: Retained<GlowButton>,
    delete: Retained<GlowButton>,
    quit: Retained<GlowButton>,
    create: Retained<GlowButton>,
    /// 侧栏底下打开统计窗口的那个小按钮。留着它，它才在。
    _stats: Retained<GlowButton>,
    /// 统计窗口。头一回要它的时候才建。
    figures: RefCell<Option<Rc<Figures>>>,
    /// 读会话记录、算统计的那个线程，统计窗口和首页共用。做样子的时候没有：不去读真的记录。
    desk: Option<Rc<Desk>>,
    /// 各个 profile 这三十天什么时候在用，按名字记：换一个看的时候先有上回的数。
    recents: RefCell<HashMap<String, Recent>>,
    /// “Settings”那一行：整行都能点，画在画布上，这个按钮只管接点击（和键盘、读屏）。
    toggle: Retained<GlowButton>,
    /// 设置开了多少，0 到 1。
    fold: theme::Tween,
    folding: Cell<bool>,
    /// 设置里的控件现在摆在哪一处：有数的那处（假）还是没数的那处（真）。还没摆过就没有。
    seated: Cell<Option<bool>>,
    /// 首页上回替谁问的、什么时候问的。
    heat_asked: RefCell<Option<(String, Instant)>>,
    /// 各个数据目录占了多少地方：在别的线程上数，数完从这条通道送回来。
    sizes: RefCell<HashMap<String, Sized>>,
    counted: (Sender<Counted>, Receiver<Counted>),
    places: Places,
    /// 旁边的命令行程序。找不到的话，只能看和改外观。
    cli: Option<PathBuf>,
    /// 选中的是哪个名字。按名字记：列表变了也跟得住。
    selected: RefCell<Option<String>>,
    job: RefCell<Option<Job>>,
    /// 探测用：不读磁盘，就显示这几个。
    sample: Option<Vec<Entry>>,
}

impl Manager {
    fn build(
        mtm: MainThreadMarker,
        app: Retained<NSApplication>,
        places: Places,
        sample: Option<Vec<Entry>>,
    ) -> Rc<Self> {
        let slot: Slot = Rc::new(RefCell::new(None));
        // 内容一直铺到窗口顶上，标题栏是透明的、不写标题：红绿灯直接浮在侧栏上。
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::FullSizeContentView;
        let whole = rect(0.0, 0.0, WIDTH, HEIGHT);
        // SAFETY: 在主线程上（有 `mtm`），参数都是普通的值。
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                whole,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: 窗口由这个结构留着，不要它被关掉时自己释放。
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Claude Profiles"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setTitlebarAppearsTransparent(true);
        // 窗口是不透明的：底色自己画，一直铺到顶。
        let canvas = Canvas::new(mtm, slot.clone());
        window.setContentView(Some(&canvas));
        window.setInitialFirstResponder(Some(&canvas));
        window.center();

        // 列表：一块能滚的地方，行是放在里面的按钮。平时看不见滚动条，行多了才有。
        let list_frame = rect(0.0, ROW_TOP - 2.0, SIDE, LIST_BOTTOM - (ROW_TOP - 2.0));
        let scroll = NSScrollView::initWithFrame(mtm.alloc(), list_frame);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        let list = Flipped::new(mtm, rect(0.0, 0.0, SIDE, 0.0));
        scroll.setDocumentView(Some(&list));
        canvas.addSubview(&scroll);

        let handler = Handler::new(mtm, slot.clone());
        let target: &AnyObject = &handler;
        let button = |title: &str, kind: Kind, action: Sel, frame: NSRect| {
            let button = GlowButton::new(mtm, title, kind, frame, target, action);
            canvas.addSubview(&button);
            button
        };
        let switch = |title: &str, action: Sel, x: f64, width: f64| {
            button(
                title,
                Kind::Switch,
                action,
                rect(x, set_y(LINE_SHOW, false) + 7.0, width, 30.0),
            )
        };
        let (primary_frame, quit_frame) = head_frames("Open");
        let primary = button("Open", Kind::Primary, sel!(primary:), primary_frame);
        // 回车键对应它。
        primary.setKeyEquivalent(&NSString::from_str("\r"));
        // 小胶囊按钮：字有多宽就占多宽，靠着那一行的右边。
        let pill = |title: &str, action: Sel, line: usize| {
            let wide = pill_wide(title);
            button(
                title,
                Kind::Link,
                action,
                rect(
                    SET_RIGHT - wide,
                    set_y(line, false) + (SET_STEP - PILL) / 2.0,
                    wide,
                    PILL,
                ),
            )
        };
        let reveal = pill("Reveal", sel!(reveal:), LINE_FOLDER);
        reveal.describe("Show in Finder");
        reveal.setToolTip(Some(&NSString::from_str("Show the data folder in Finder")));
        let record = pill(record_title(None, false), sel!(record:), LINE_SHORTCUT);
        record.setToolTip(Some(&NSString::from_str(
            "A key combination that brings this profile's Claude to the front from anywhere. Works while it is running.",
        )));
        let border = switch("Border", sel!(border:), VALUE, 84.0);
        let label = switch("Label", sel!(label:), VALUE + 92.0, 78.0);
        let menu = switch("Menu bar", sel!(menu:), VALUE + 178.0, 100.0);
        let delete_wide = pill_wide("Delete profile…");
        let delete = button(
            "Delete profile…",
            Kind::Plain,
            sel!(remove:),
            rect(RIGHT - delete_wide, FOOT_Y, delete_wide, PILL),
        );
        // 只在它运行着的时候出现：请它的 Claude 退出。
        let quit = button("Quit", Kind::Quiet, sel!(quit:), quit_frame);
        // “新建”是列表里的最后一行，跟着列表一起滚。
        let create = GlowButton::new(
            mtm,
            "New profile",
            Kind::Add,
            row_rect(0),
            target,
            sel!(create:),
        );
        create.setToolTip(Some(&NSString::from_str("⌘N")));
        // 侧栏右下角：打开统计窗口。
        let stats_wide = pill_wide("Statistics");
        let stats = button(
            "Statistics",
            Kind::Link,
            sel!(stats:),
            rect(SIDE - 14.0 - stats_wide, HEIGHT - 22.0 - PILL, stats_wide, PILL),
        );
        stats.setToolTip(Some(&NSString::from_str(
            "Usage from the Claude Code sessions on this Mac (⌘T)",
        )));
        list.addSubview(&create);
        let toggle = button("", Kind::Plain, sel!(fold:), fold_head(0.0, false));
        toggle.describe("Settings");
        toggle.setToolTip(Some(&NSString::from_str(
            "Color, border, label, menu bar item, shortcut and data folder",
        )));
        let swatches: Vec<Retained<GlowButton>> = PALETTE
            .iter()
            .enumerate()
            .map(|(index, (name, color))| {
                let swatch = button(name, Kind::Swatch, sel!(color:), swatch_rect(index, false));
                swatch.setTag(index as isize);
                swatch.set_tint(*color);
                swatch.describe(&format!("{name} color"));
                swatch
            })
            .collect();

        let (bar, windows, items) = main_menu(mtm, target);
        app.setMainMenu(Some(&bar));
        app.setWindowsMenu(Some(&windows));

        let cli = std::env::current_exe()
            .ok()
            .map(|me| me.with_file_name(CLI))
            .filter(|cli| cli.is_file());
        let manager = Rc::new(Self {
            mtm,
            app,
            window,
            canvas,
            handler,
            scroll,
            list,
            rows: RefCell::new(Vec::new()),
            swatches,
            items,
            shown: RefCell::new(None),
            primary,
            reveal,
            record,
            recording: Cell::new(false),
            border,
            label,
            menu,
            delete,
            quit,
            create,
            _stats: stats,
            figures: RefCell::new(None),
            desk: sample.is_none().then(|| Rc::new(Desk::new(&places))),
            recents: RefCell::new(sample.as_deref().map(sample_recents).unwrap_or_default()),
            toggle,
            fold: theme::Tween::new(0.0, FOLD_SECS),
            folding: Cell::new(false),
            seated: Cell::new(Some(false)),
            heat_asked: RefCell::new(None),
            sizes: RefCell::new(HashMap::new()),
            counted: std::sync::mpsc::channel(),
            places,
            cli,
            selected: RefCell::new(None),
            job: RefCell::new(None),
            sample,
        });
        *slot.borrow_mut() = Some(manager.clone());
        manager.refresh();
        manager
    }

    /// 打开统计窗口，已经开着就拿到前面来。
    fn show_stats(&self) {
        let Some(desk) = &self.desk else {
            return;
        };
        let figures = self
            .figures
            .borrow_mut()
            .get_or_insert_with(|| Figures::new(self.mtm, desk.clone()))
            .clone();
        figures.show();
    }

    /// 那个线程答回来的：统计窗口的给统计窗口，首页的记到名下。再看首页该不该重问。
    fn tally(&self, entries: &[Entry], selected: usize) {
        let Some(desk) = &self.desk else {
            return;
        };
        for answer in desk.answers() {
            match answer.who {
                Who::Figures => {
                    if let Some(figures) = self.figures.borrow().as_ref() {
                        figures.accept(answer);
                    }
                }
                Who::Home => {
                    // 问过以后列表变了的话，位置对不上名字：这一回不要，下面会重问。
                    let Some(Owner::Profile(index)) = answer.only else {
                        continue;
                    };
                    let asked = self.heat_asked.borrow();
                    let Some((name, _)) = asked.as_ref() else {
                        continue;
                    };
                    if entries.get(index).is_some_and(|entry| &entry.name == name) {
                        self.recents
                            .borrow_mut()
                            .insert(name.clone(), Recent::of(&answer.report));
                    }
                }
            }
        }
        let Some(entry) = entries.get(selected) else {
            return;
        };
        let due = self.heat_asked.borrow().as_ref().is_none_or(|(name, at)| {
            name != &entry.name || at.elapsed().as_secs() >= HEAT_SECS
        });
        if due {
            *self.heat_asked.borrow_mut() = Some((entry.name.clone(), Instant::now()));
            desk.ask(Who::Home, Period::Month, Some(Owner::Profile(selected)));
        }
    }

    fn entries(&self) -> Vec<Entry> {
        match &self.sample {
            Some(sample) => sample.clone(),
            None => read_entries(&self.places),
        }
    }

    /// 选中的那个 profile 现在的样子。
    fn current(&self) -> Option<Entry> {
        let selected = self.selected.borrow().clone()?;
        self.entries()
            .into_iter()
            .find(|entry| entry.name == selected)
    }

    /// 设置里的控件跟着卡片开了多少走：开过大半才显出来，越开越实；“Settings”那一行跟着卡片的上沿。
    /// `any` 是有没有选中的 profile：没有的话它们都不在。
    fn unfold(&self, any: bool) {
        let fold = self.fold.value();
        let alpha = ((fold - FOLD_SHOWS) / (1.0 - FOLD_SHOWS)).clamp(0.0, 1.0);
        let hidden = !any || alpha <= 0.0;
        for button in [&self.reveal, &self.record, &self.border, &self.label, &self.menu]
            .into_iter()
            .chain(&self.swatches)
        {
            if button.isHidden() != hidden {
                button.setHidden(hidden);
            }
            button.setAlphaValue(alpha);
        }
        let quiet = self.quiet();
        self.toggle.place(fold_head(fold, quiet));
        // 卡片换了地方（有数和没数的时候不在一处）：里面的控件跟过去。
        if self.seated.replace(Some(quiet)) != Some(quiet) {
            for (index, swatch) in self.swatches.iter().enumerate() {
                swatch.place(swatch_rect(index, quiet));
            }
            for (slot, switch) in [&self.border, &self.label, &self.menu].into_iter().enumerate() {
                switch.place(switch_rect(slot, quiet));
            }
            self.reveal.place(pill_rect("Reveal", LINE_FOLDER, quiet));
            let title = self.record.title().to_string();
            self.record.place(pill_rect(&title, LINE_SHORTCUT, quiet));
        }
    }

    /// 选中的那个账号是不是数出来了、而且一次都没用过。
    fn quiet(&self) -> bool {
        self.selected
            .borrow()
            .as_ref()
            .and_then(|name| self.recents.borrow().get(name).map(Recent::quiet))
            .unwrap_or(false)
    }

    /// 设置正在开或者收：一帧一帧跟着走，到位了就停。
    fn fold_tick(self: &Rc<Self>) {
        self.canvas.fold(self.fold.value());
        self.unfold(self.selected.borrow().is_some());
        if !self.fold.moving() {
            self.folding.set(false);
            return;
        }
        let me = self.clone();
        let _ = super::after(1.0 / 60.0, move || me.fold_tick());
    }

    /// 重读一遍，让窗口和控件对上现在的情况。
    fn refresh(&self) {
        let entries = self.entries();
        let wanted = self.selected.borrow().clone();
        let selected = wanted
            .and_then(|name| entries.iter().position(|entry| entry.name == name))
            .unwrap_or(0);
        *self.selected.borrow_mut() = entries.get(selected).map(|entry| entry.name.clone());
        let note = self
            .job
            .borrow()
            .as_ref()
            .map(|job| job.what.clone())
            .unwrap_or_default();
        let busy = !note.is_empty();
        let mut entries = entries;
        if let Some(entry) = entries.get_mut(selected) {
            entry.size = self.size_text(entry);
        }
        let entry = entries.get(selected).cloned();
        // 没有选中的了就没得录。
        if entry.is_none() {
            self.recording.set(false);
        }
        let recording = self.recording.get();
        self.sync_rows(&entries, selected);
        self.tally(&entries, selected);
        let recent = entry
            .as_ref()
            .and_then(|entry| self.recents.borrow().get(&entry.name).cloned());
        self.canvas.show(Model {
            entries,
            selected,
            note,
            recording,
            minute: now_ms() / 60_000,
            recent,
            fold: self.fold.value(),
        });
        // 快捷键那一行的小按钮：叫什么跟着状态走，字有多宽就占多宽，靠右。
        let title = record_title(
            entry.as_ref().and_then(|entry| entry.look.shortcut),
            recording,
        );
        if self.record.title().to_string() != title {
            self.record.set_name(title);
            self.record.place(pill_rect(title, LINE_SHORTCUT, self.quiet()));
        }

        for button in [&self.primary, &self.delete, &self.toggle] {
            if button.isHidden() != entry.is_none() {
                button.setHidden(entry.is_none());
            }
        }
        self.unfold(entry.is_some());
        // “退出”只在它运行着的时候有。
        let idle = !entry.as_ref().is_some_and(|entry| entry.running.is_some());
        if self.quit.isHidden() != idle {
            self.quit.setHidden(idle);
        }
        if self.create.isEnabled() == busy {
            self.create.setEnabled(!busy);
        }
        let title = match &entry {
            Some(entry) if entry.running.is_some() => "Bring to Front",
            _ => "Open",
        };
        // 菜单栏里的那三项跟着走：Open、Show in Finder、Delete…。
        for (index, item) in self.items.iter().enumerate() {
            let usable = match index {
                0 | 2 => entry.is_some() && !busy,
                _ => entry.is_some(),
            };
            item.setEnabled(usable);
            if index == 0 {
                item.setTitle(&NSString::from_str(title));
            }
        }
        if let Some(entry) = entry {
            if self.primary.title().to_string() != title {
                self.primary.set_name(title);
                let (primary, quit) = head_frames(title);
                self.primary.place(primary);
                self.quit.place(quit);
            }
            for button in [&self.primary, &self.border, &self.label, &self.menu] {
                button.set_tint(entry.look.color);
            }
            for button in [&self.primary, &self.delete] {
                if button.isEnabled() == busy {
                    button.setEnabled(!busy);
                    NSView::setNeedsDisplay(button, true);
                }
            }
            self.border.set_on(entry.look.border);
            self.label.set_on(entry.look.label);
            self.menu.set_on(entry.look.menu);
            for (swatch, (_, color)) in self.swatches.iter().zip(PALETTE.iter()) {
                swatch.set_on(*color == entry.look.color);
            }
        }
    }

    /// 让列表里的行和现有的 profile 对上：多了的拿掉，少了的补上，再各自换上名字、颜色、状态。
    fn sync_rows(&self, entries: &[Entry], selected: usize) {
        let mut rows = self.rows.borrow_mut();
        while rows.len() > entries.len() {
            if let Some(row) = rows.pop() {
                row.removeFromSuperview();
            }
        }
        let target: &AnyObject = &self.handler;
        while rows.len() < entries.len() {
            let index = rows.len();
            let row = GlowButton::new(self.mtm, "", Kind::Row, row_rect(index), target, sel!(row:));
            row.setTag(index as isize);
            self.list.addSubview(&row);
            rows.push(row);
        }
        // 最后一行是“新建”。
        self.create.place(row_rect(entries.len()));
        let wanted = NSSize::new(SIDE, 4.0 + ((entries.len() + 1) as f64) * ROW_STEP);
        let now = self.list.frame().size;
        if now.width != wanted.width || now.height != wanted.height {
            self.list.setFrameSize(wanted);
        }
        self.list.select((!entries.is_empty()).then_some(selected));
        let (pressures, best) = standing(entries);
        for (index, (row, entry)) in rows.iter().zip(entries).enumerate() {
            row.set_hint(&pressures[index].map_or_else(String::new, |used| format!("{used}%")));
            row.set_strong(best == Some(index));
            row.set_name(&entry.name);
            row.set_tint(entry.look.color);
            row.set_live(entry.running.is_some());
            row.set_on(index == selected);
            let mut said = match entry.running {
                Some(_) => format!("{}, running", entry.name),
                None => entry.name.clone(),
            };
            if let Some(used) = pressures[index] {
                said = format!("{said}, {used}% used");
            }
            if best == Some(index) {
                said.push_str(", most headroom");
            }
            row.describe(&said);
        }
        // 选中的换了人：把它滚到看得见的地方。
        let name = entries.get(selected).map(|entry| entry.name.clone());
        if *self.shown.borrow() != name {
            if name.is_some() {
                self.list
                    .scrollRectToVisible(theme::inset(row_rect(selected), -4.0));
            }
            *self.shown.borrow_mut() = name;
        }
        // 滚动条该不该出现，由内容的高度定。
        self.scroll
            .reflectScrolledClipView(&self.scroll.contentView());
    }

    /// 键盘焦点在列表的哪一行上（不在行上就是没有）。
    fn focused_row(&self) -> bool {
        self.rows.borrow().iter().any(|row| row.focused())
    }

    fn act(self: &Rc<Self>, act: Act) {
        match act {
            Act::Row(index) => {
                self.recording.set(false);
                let name = self.entries().get(index).map(|entry| entry.name.clone());
                if name.is_some() {
                    *self.selected.borrow_mut() = name;
                }
            }
            Act::Step(step) => {
                self.recording.set(false);
                let entries = self.entries();
                let current = self.selected.borrow().clone();
                let selected = current
                    .and_then(|name| entries.iter().position(|entry| entry.name == name))
                    .unwrap_or(0);
                let Some(next) = stepped(selected, step, entries.len()) else {
                    return;
                };
                *self.selected.borrow_mut() = entries.get(next).map(|entry| entry.name.clone());
                // 焦点本来在某一行上的话，跟着挪到新选中的那一行。
                let follow = self.focused_row();
                self.refresh();
                if follow && let Some(row) = self.rows.borrow().get(next) {
                    self.window.makeFirstResponder(Some(row));
                }
                return;
            }
            Act::Color(index) => {
                if let Some((_, color)) = PALETTE.get(index) {
                    self.restyle(|look| look.color = *color);
                }
            }
            Act::Border => self.restyle(|look| look.border = !look.border),
            Act::Label => self.restyle(|look| look.label = !look.label),
            Act::Menu => self.restyle(|look| look.menu = !look.menu),
            Act::Reveal => self.reveal(),
            Act::Primary => {
                if let Some(entry) = self.current() {
                    self.start(
                        &["launch", &entry.name],
                        format!("Opening {}…", entry.name),
                        None,
                    );
                }
            }
            Act::Delete => self.ask_delete(),
            Act::Quit => self.quit_profile(),
            Act::Create => self.ask_create(),
            Act::Stats => self.show_stats(),
            Act::Fold => {
                let open = self.fold.target() < 0.5;
                // 收起来的话，录到一半的快捷键就不录了。
                if !open {
                    self.recording.set(false);
                }
                self.fold.aim(if open { 1.0 } else { 0.0 }, Access::now().still);
                if !self.folding.replace(true) {
                    self.fold_tick();
                }
            }
            Act::Record => {
                if self.recording.get() {
                    self.recording.set(false);
                } else if self
                    .current()
                    .is_some_and(|entry| entry.look.shortcut.is_some())
                {
                    self.restyle(|look| look.shortcut = None);
                } else {
                    // 键要送到画布上才录得到：把键盘焦点交给它。
                    self.recording.set(true);
                    self.window.makeFirstResponder(Some(&self.canvas));
                }
            }
            Act::Keys(keys) => {
                self.recording.set(false);
                if let Some(keys) = keys {
                    self.assign(keys);
                }
            }
        }
        self.refresh();
    }

    /// 选中的那个 profile “占了多少地方、哪天建的”。大小在别的线程上数（目录大的话要数一阵），
    /// 数完之前先写“Measuring…”，之后隔一阵重数一次。
    fn size_text(&self, entry: &Entry) -> String {
        if self.sample.is_some() {
            return "1.2 GB  ·  created Jun 30".to_owned();
        }
        let mut sizes = self.sizes.borrow_mut();
        while let Ok((name, bytes)) = self.counted.1.try_recv() {
            let known = sizes.entry(name).or_insert_with(Sized::new);
            known.bytes = Some(bytes);
            known.counting = false;
        }
        let known = sizes.entry(entry.name.clone()).or_insert_with(Sized::new);
        let due = known
            .asked
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(SIZE_SECS));
        if due && !known.counting {
            known.counting = true;
            known.asked = Some(Instant::now());
            let (name, folder, done) = (
                entry.name.clone(),
                entry.folder.clone(),
                self.counted.0.clone(),
            );
            std::thread::spawn(move || {
                let _ = done.send((name, crate::disk::folder_bytes(&folder)));
            });
        }
        let size = match known.bytes {
            Some(bytes) => crate::disk::human(bytes),
            None => "Measuring…".to_owned(),
        };
        match crate::disk::created(&entry.folder) {
            Some(day) => format!("{size}  ·  created {day}"),
            None if entry.folder.exists() => size,
            None => "no data yet".to_owned(),
        }
    }

    /// 改选中那个 profile 的外观设置。正在运行的话，它自己会发现文件变了。
    fn restyle(&self, change: impl FnOnce(&mut Look)) {
        let Some(entry) = self.current() else {
            return;
        };
        let Ok(profile) = Profile::new(&self.places.root, &entry.name) else {
            return;
        };
        let mut look = look::load(&profile);
        change(&mut look);
        if let Err(e) = look::save(&profile, &look) {
            self.tell("Couldn't save the setting", &e.to_string());
        }
    }

    /// 把这组键设成选中那个 profile 的快捷键。别的 profile 已经用着同一组就不设：
    /// 系统里同一组键只有一个登记得上，后来的那个会悄悄失灵。
    fn assign(&self, keys: Shortcut) {
        let Some(current) = self.current() else {
            return;
        };
        let taken = self
            .entries()
            .into_iter()
            .find(|entry| entry.name != current.name && entry.look.shortcut == Some(keys));
        if let Some(other) = taken {
            self.tell(
                "That shortcut is already in use",
                &format!(
                    "{} is the shortcut for {}. Pick another one, or clear it there first.",
                    keys.symbols(),
                    other.name
                ),
            );
            return;
        }
        self.restyle(|look| look.shortcut = Some(keys));
    }

    fn reveal(&self) {
        let Some(entry) = self.current() else {
            return;
        };
        // 还没启动过的话数据目录还不存在，那就打开它上面那一层。
        let folder = if tools::exists(&entry.folder) {
            Some(entry.folder.as_path())
        } else {
            entry.folder.parent()
        };
        if let Some(Err(e)) = folder.map(tools::open_file) {
            self.tell("Couldn't open the folder", &e);
        }
    }

    /// 请选中的那个 profile 的 Claude 退出（和在它里面按 ⌘Q 一样，它可以先收尾）。
    fn quit_profile(&self) {
        let Some(pid) = self.current().and_then(|entry| entry.running) else {
            return;
        };
        let asked = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .is_some_and(|app| app.terminate());
        if !asked {
            self.tell(
                "Couldn't ask it to quit",
                "Switch to that Claude and quit it there with ⌘Q.",
            );
        }
    }

    /// 菜单栏图标请我们到前台来并选中某个 profile：它把名字写在一个小文件里。读到了就照办，并把文件删掉。
    fn summoned(&self) {
        if self.sample.is_some() {
            return;
        }
        let path = crate::manager::select_path(&self.places);
        let Ok(name) = std::fs::read_to_string(&path) else {
            return;
        };
        let _ = std::fs::remove_file(&path);
        let name = name.trim();
        if self.entries().iter().any(|entry| entry.name == name) {
            *self.selected.borrow_mut() = Some(name.to_owned());
        }
        self.window.makeKeyAndOrderFront(None);
        #[allow(deprecated)]
        self.app.activateIgnoringOtherApps(true);
    }

    fn ask_delete(self: &Rc<Self>) {
        let Some(entry) = self.current() else {
            return;
        };
        if entry.running.is_some() {
            self.tell(
                &format!("{} is running", entry.name),
                "Quit its Claude first, then delete the profile.",
            );
            return;
        }
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str(&format!("Delete “{}”?", entry.name)));
        alert.setInformativeText(&NSString::from_str(
            "This removes its Dock app and its copy of Claude. Its data stays on disk unless you tick the box below, so creating a profile with the same name later brings the sign-in back.",
        ));
        alert.setShowsSuppressionButton(true);
        if let Some(also) = alert.suppressionButton() {
            also.setTitle(&NSString::from_str(
                "Also delete its data (sign-in and local settings)",
            ));
        }
        alert.addButtonWithTitle(&NSString::from_str("Delete"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return;
        }
        let with_data = alert
            .suppressionButton()
            .is_some_and(|also| also.state() == NSControlStateValueOn);
        self.delete_named(&entry.name, with_data);
    }

    fn delete_named(&self, name: &str, with_data: bool) {
        let mut args = vec!["profile", "delete", name];
        if with_data {
            args.push("--with-data");
        }
        self.start(&args, format!("Deleting {name}…"), None);
    }

    fn ask_create(self: &Rc<Self>) {
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str("New Profile"));
        alert.setInformativeText(&NSString::from_str(
            "Name it after the account, for example work or personal. The name shows in the Dock and on the window label.",
        ));
        let field = NSTextField::textFieldWithString(&NSString::new(), self.mtm);
        field.setFrame(rect(0.0, 0.0, 260.0, 24.0));
        field.setPlaceholderString(Some(&NSString::from_str("Name")));
        alert.setAccessoryView(Some(&field));
        alert.addButtonWithTitle(&NSString::from_str("Create"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        alert.window().setInitialFirstResponder(Some(&field));
        if alert.runModal() != NSAlertFirstButtonReturn {
            return;
        }
        self.create_named(field.stringValue().to_string().trim());
    }

    fn create_named(&self, name: &str) {
        if let Err(e) = profile::validate_name(name) {
            self.tell("That name won't work", &name_problem(e));
            return;
        }
        if self.entries().iter().any(|entry| entry.name == name) {
            self.tell(
                "That name is taken",
                &format!("There is already a profile called “{name}”."),
            );
            return;
        }
        self.start(
            &["profile", "create", name],
            format!("Creating {name}… (cloning Claude takes a few seconds)"),
            Some(name.to_owned()),
        );
    }

    /// 叫旁边的命令行程序去做一件事。一次只做一件；做完没有由 `tick` 来看。
    fn start(&self, args: &[&str], what: String, select: Option<String>) {
        if self.job.borrow().is_some() {
            return;
        }
        let Some(cli) = &self.cli else {
            self.tell(
                "Part of the app is missing",
                "The claude-profiles command-line program should sit next to this one. Reinstall with: claude-profiles manager install",
            );
            return;
        };
        let output = std::env::temp_dir().join(format!(
            "claude-profiles-manager-{}.txt",
            std::process::id()
        ));
        let sinks = std::fs::File::create(&output).and_then(|file| Ok((file.try_clone()?, file)));
        let (out, err) = match sinks {
            Ok((out, err)) => (Stdio::from(out), Stdio::from(err)),
            Err(_) => (Stdio::null(), Stdio::null()),
        };
        let spawned = Command::new(cli)
            .args(args)
            .env(profile::ENV_ROOT, &self.places.root)
            .env(profile::ENV_ORIGINAL, &self.places.original)
            .env(profile::ENV_APPS, &self.places.apps)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn();
        match spawned {
            Ok(child) => {
                *self.job.borrow_mut() = Some(Job {
                    child,
                    what,
                    output,
                    select,
                });
            }
            Err(e) => self.tell("Couldn't run claude-profiles", &e.to_string()),
        }
    }

    /// 交出去的那件事做完了没有。做完了：成了就选中新建的那个，没成就把命令行说的话给人看。
    fn settle(&self) {
        let finished = match self.job.borrow_mut().as_mut() {
            Some(job) => match job.child.try_wait() {
                Ok(Some(status)) => Some(status.success()),
                Ok(None) => None,
                Err(_) => Some(false),
            },
            None => None,
        };
        let Some(succeeded) = finished else {
            return;
        };
        let Some(job) = self.job.borrow_mut().take() else {
            return;
        };
        let said = std::fs::read_to_string(&job.output).unwrap_or_default();
        let _ = std::fs::remove_file(&job.output);
        if succeeded {
            if job.select.is_some() {
                *self.selected.borrow_mut() = job.select;
            }
        } else {
            let said = said.trim();
            let tail: String = said
                .chars()
                .skip(said.chars().count().saturating_sub(600))
                .collect();
            self.refresh();
            self.tell(
                &format!("{} didn't work", job.what.trim_end_matches('…')),
                &tail,
            );
        }
    }

    fn tell(&self, title: &str, detail: &str) {
        // 测试的时候没有人来点“好”，就只记下来。
        if std::env::var_os(ENV_SECS).is_some() {
            eprintln!("{title}: {detail}");
            return;
        }
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(detail));
        alert.runModal();
    }

    /// 每半秒一次：看交出去的事、重读、窗口被关了就退出。
    fn tick(self: &Rc<Self>) {
        // 两个窗口都关了才退出：只留着统计窗口看也行。
        let charts = self.figures.borrow().as_ref().is_some_and(|figures| figures.visible());
        if !self.window.isVisible() && !charts {
            self.app.terminate(None);
            return;
        }
        self.settle();
        self.summoned();
        self.refresh();
        let me = self.clone();
        let _ = super::after(TICK_SECS, move || me.tick());
    }

    /// 测试用：照着步骤自己点。能点真按钮的就点真按钮。
    fn perform(self: &Rc<Self>, step: &str) {
        let click = |button: &NSButton| {
            // SAFETY: 在主线程上，发送者传空是允许的。
            unsafe { button.performClick(None) }
        };
        match step.split_once(':') {
            Some(("select", name)) => {
                *self.selected.borrow_mut() = Some(name.to_owned());
                self.refresh();
            }
            Some(("color", index)) => {
                if let Ok(index) = index.parse() {
                    self.act(Act::Color(index));
                }
            }
            Some(("create", name)) => {
                self.create_named(name);
                self.refresh();
            }
            _ => match step {
                "wait" => {}
                "primary" => click(&self.primary),
                "border" => click(&self.border),
                "label" => click(&self.label),
                "menu" => click(&self.menu),
                "delete" => {
                    if let Some(entry) = self.current() {
                        self.delete_named(&entry.name, true);
                        self.refresh();
                    }
                }
                _ => eprintln!("unknown step {step:?}"),
            },
        }
    }
}

/// 菜单栏：应用菜单（关于、隐藏、退出）、File（新建、关窗口）、Edit（剪贴：没有它们，输名字的框里按不了 ⌘V）、
/// Profile（对选中的那个：打开、在 Finder 里显示、删除）、Window。
/// 返回整条菜单栏、Window 菜单（交给系统去填窗口列表）、Profile 菜单里那三项（要跟着选中的情况变）。
fn main_menu(
    mtm: MainThreadMarker,
    target: &AnyObject,
) -> (
    Retained<NSMenu>,
    Retained<NSMenu>,
    Vec<Retained<NSMenuItem>>,
) {
    let item = |title: &str, action: Option<Sel>, key: &str| {
        // SAFETY: 标题和快捷键是有效的字符串；选择器由 AppKit 自己的类或者 `Handler` 实现。
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                action,
                &NSString::from_str(key),
            )
        }
    };
    // 发给我们自己的那几项：目标对象由管理窗口留着，活到进程结束。
    let ours = |title: &str, action: Sel, key: &str| {
        let entry = item(title, Some(action), key);
        // SAFETY: 目标对象实现了这个选择器，活得比菜单久。
        unsafe { entry.setTarget(Some(target)) };
        entry
    };
    let bar = NSMenu::new(mtm);
    let add = |title: &str, entries: &[Retained<NSMenuItem>]| {
        let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title));
        for entry in entries {
            menu.addItem(entry);
        }
        let holder = item(title, None, "");
        holder.setSubmenu(Some(&menu));
        bar.addItem(&holder);
        menu
    };
    let others = item("Hide Others", Some(sel!(hideOtherApplications:)), "h");
    others
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    add(
        "Claude Profiles",
        &[
            item(
                "About Claude Profiles",
                Some(sel!(orderFrontStandardAboutPanel:)),
                "",
            ),
            NSMenuItem::separatorItem(mtm),
            item("Hide Claude Profiles", Some(sel!(hide:)), "h"),
            others,
            item("Show All", Some(sel!(unhideAllApplications:)), ""),
            NSMenuItem::separatorItem(mtm),
            item("Quit Claude Profiles", Some(sel!(terminate:)), "q"),
        ],
    );
    add(
        "File",
        &[
            ours("New Profile…", sel!(create:), "n"),
            NSMenuItem::separatorItem(mtm),
            item("Close Window", Some(sel!(performClose:)), "w"),
        ],
    );
    add(
        "Edit",
        &[
            item("Undo", Some(sel!(undo:)), "z"),
            item("Redo", Some(sel!(redo:)), "Z"),
            NSMenuItem::separatorItem(mtm),
            item("Cut", Some(sel!(cut:)), "x"),
            item("Copy", Some(sel!(copy:)), "c"),
            item("Paste", Some(sel!(paste:)), "v"),
            item("Select All", Some(sel!(selectAll:)), "a"),
        ],
    );
    let items = vec![
        ours("Open", sel!(primary:), "o"),
        ours("Show in Finder", sel!(reveal:), "R"),
        // ⌘⌫，和 Finder 里“移到废纸篓”一样。
        ours("Delete…", sel!(remove:), "\u{8}"),
    ];
    let profile = add(
        "Profile",
        &[
            items[0].clone(),
            items[1].clone(),
            NSMenuItem::separatorItem(mtm),
            items[2].clone(),
        ],
    );
    // 这三项能不能用由我们说了算（看有没有选中的 profile、是不是正忙着），不让系统自己猜。
    profile.setAutoenablesItems(false);
    let windows = add(
        "Window",
        &[
            item("Minimize", Some(sel!(performMiniaturize:)), "m"),
            NSMenuItem::separatorItem(mtm),
            ours("Statistics", sel!(stats:), "t"),
            NSMenuItem::separatorItem(mtm),
            item("Bring All to Front", Some(sel!(arrangeInFront:)), ""),
        ],
    );
    (bar, windows, items)
}

/// 打开管理窗口，一直到它被关掉。
pub fn run(places: Places) -> ExitCode {
    let Some((mtm, app)) = super::start(NSApplicationActivationPolicy::Regular) else {
        return ExitCode::FAILURE;
    };
    let manager = Manager::build(mtm, app.clone(), places, None);
    manager.window.makeKeyAndOrderFront(None);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    manager.tick();

    if let Ok(script) = std::env::var(ENV_SCRIPT) {
        for (index, step) in script.split(',').enumerate() {
            let (me, step) = (manager.clone(), step.trim().to_owned());
            let _ = super::after(1.0 + index as f64, move || me.perform(&step));
        }
    }
    if let Some(secs) = std::env::var(ENV_SECS)
        .ok()
        .and_then(|secs| secs.parse::<u64>().ok())
    {
        let quit = app.clone();
        let _ = super::after(secs as f64, move || quit.terminate(None));
        // 主线程万一卡住，还有另一个线程兜底。
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs + 3));
            std::process::exit(1);
        });
    }
    app.run();
    ExitCode::SUCCESS
}

/// 探测用的几个做样子的 profile：`count` 是要几个（0 就是空的；多了能看列表滚起来什么样）。
fn samples(count: usize) -> Vec<Entry> {
    let sample = |name: &str, color: usize, running: Option<i32>| Entry {
        name: name.to_owned(),
        look: Look {
            // 在运行的那个设了快捷键，别的没有：两种样子都看得到。
            shortcut: running.and_then(|_| Shortcut::parse("ctrl+opt+1")),
            ..Look::with_color(PALETTE[color % PALETTE.len()].1)
        },
        running,
        version: "18.19841.1".to_owned(),
        folder: PathBuf::from(format!(
            "/Users/me/Library/Application Support/claude-profiles/profiles/{name}/Claude-{name}"
        )),
        // 头两个有用量，别的没有：两种样子都看得到，也有的比。
        usage: match (running, name) {
            (None, "personal") => Some(Usage {
                five_hour: Some(12),
                weekly: Some(31),
                at_ms: now_ms().saturating_sub(26 * 3_600_000),
                five_hour_window: Window::Over { next_ms: None },
                weekly_window: Window::Until {
                    at_ms: now_ms() + 3 * 24 * 3_600_000,
                    guessed: false,
                },
            }),
            _ => None,
        }
        .or(running.map(|_| Usage {
            five_hour: Some(39),
            weekly: Some(92),
            at_ms: now_ms().saturating_sub(40 * 60_000),
            five_hour_window: Window::Until {
                at_ms: now_ms() + 138 * 60_000,
                guessed: false,
            },
            weekly_window: Window::Until {
                at_ms: now_ms() + (2 * 24 + 4) * 3_600_000 + 60_000,
                guessed: false,
            },
        })),
        size: String::new(),
    };
    let named = [
        sample("work", 1, Some(4242)),
        sample("personal", 0, None),
        sample("side project", 2, None),
        sample("客户", 4, None),
    ];
    let extra = (named.len()..count).map(|index| sample(&format!("client {index}"), index, None));
    named.into_iter().chain(extra).take(count).collect()
}

/// 做样子的 profile 各自三十天的数：头一个白天忙，第二个晚上和周末忙，别的没有数。
fn sample_recents(entries: &[Entry]) -> HashMap<String, Recent> {
    let shape = |busy: fn(usize, usize) -> u32, models: [(&str, u64); 3]| {
        let mut recent = Recent::default();
        for (day, hours) in recent.grid.iter_mut().enumerate() {
            for (hour, minutes) in hours.iter_mut().enumerate() {
                // 掺一点不整齐，别像棋盘。
                let wobble = ((day * 7 + hour * 13) % 5) as u32;
                *minutes = busy(day, hour) * (3 + wobble) * 6;
            }
        }
        recent.active = recent.grid.iter().flatten().map(|minutes| u64::from(*minutes)).sum();
        recent.parallel = recent.active * 26 / 100;
        recent.prompts = recent.active / 3;
        recent.replies = recent.prompts * 24;
        recent.sessions = recent.active / 90;
        recent.projects = 6;
        // 三十天，头一天是星期六：周末照这个 profile 的习惯忙或者闲。
        recent.first_day = 1_794_009_600;
        recent.days = (0..30usize)
            .map(|day| {
                let weekday = (day + 5) % 7;
                let load: u32 = (0..24).map(|hour| busy(weekday, hour)).sum();
                u64::from(load) * (40_000 + ((day * 37) % 11) as u64 * 9_000)
            })
            .collect();
        recent.output = recent.days.iter().sum();
        recent.models = models
            .iter()
            .map(|(name, share)| ((*name).to_owned(), recent.output * share / 100))
            .collect();
        recent
    };
    let office = shape(
        |day, hour| match (day, hour) {
            (0..=4, 9..=11 | 14..=17) => 3,
            (0..=4, 12..=13 | 18..=20) => 1,
            _ => 0,
        },
        [("opus-5-5", 52), ("fable-5-2", 31), ("sonnet-5-5", 17)],
    );
    let evenings = shape(
        |day, hour| match (day, hour) {
            (5..=6, 10..=22) => 2,
            (0..=4, 20..=23) => 2,
            _ => 0,
        },
        [("fable-5-2", 61), ("sonnet-5-5", 30), ("haiku-5-5", 9)],
    );
    entries
        .iter()
        // 第三个数出来了，但是一次都没用过。
        .zip([office, evenings, Recent::default()])
        .map(|(entry, recent)| (entry.name.clone(), recent))
        .collect()
}

/// 不弹出来，列出管理窗口交给辅助功能的东西（读屏的人听得到什么、各在哪）。探测用。
pub fn spoken_tree(mtm: MainThreadMarker, count: usize) -> Vec<String> {
    let app = NSApplication::sharedApplication(mtm);
    let places = Places::new(PathBuf::new(), PathBuf::new(), PathBuf::new());
    let manager = Manager::build(mtm, app, places, Some(samples(count)));
    super::ax::tree(&manager.window)
}

/// 不弹出来，把管理窗口画成一张 PNG，里面是几个做样子的 profile。探测用。
/// `open` 是把设置打开了画。
pub fn render(
    mtm: MainThreadMarker,
    dark: bool,
    count: usize,
    open: bool,
    quiet: bool,
    out: &Path,
) -> Result<(), String> {
    let app = NSApplication::sharedApplication(mtm);
    let entries = samples(count);
    let places = Places::new(PathBuf::new(), PathBuf::new(), PathBuf::new());
    let manager = Manager::build(mtm, app, places, Some(entries));
    if quiet {
        *manager.selected.borrow_mut() = manager.entries().get(2).map(|entry| entry.name.clone());
    }
    if open {
        manager.fold.snap(1.0);
    }
    manager.refresh();
    // SAFETY: AppKit 导出的两个常量，进程存续期间一直有效。
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name).ok_or("no such appearance")?;
    manager.window.setAppearance(Some(&appearance));
    super::write_png(&manager.canvas, if dark { 0.17 } else { 0.93 }, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::Version;

    fn entry(name: &str, running: Option<i32>) -> Entry {
        Entry {
            name: name.to_owned(),
            look: Look::with_color(PALETTE[0].1),
            running,
            version: "1.2".to_owned(),
            folder: PathBuf::from(format!("/data/{name}")),
            usage: None,
            size: "1.2 GB".to_owned(),
        }
    }

    #[test]
    fn the_arrow_keys_stop_at_both_ends() {
        assert_eq!(stepped(0, 1, 3), Some(1));
        assert_eq!(stepped(2, 1, 3), Some(2));
        assert_eq!(stepped(0, -1, 3), Some(0));
        assert_eq!(stepped(2, -1, 3), Some(1));
        // 列表变短了，原来选中的位置已经不存在：落到最后一个。
        assert_eq!(stepped(9, 1, 3), Some(2));
        assert_eq!(stepped(0, 1, 0), None);
    }

    #[test]
    fn the_swatches_fit_in_the_detail_pane() {
        let last = swatch_rect(PALETTE.len() - 1, false);
        assert!(last.origin.x + last.size.width < SET_RIGHT);
    }

    #[test]
    fn everything_drawn_is_also_spoken() {
        let model = Model {
            entries: vec![entry("work", Some(42)), entry("home", None)],
            selected: 0,
            note: "Opening work…".to_owned(),
            recording: false,
            minute: 0,
            recent: None,
            fold: 1.0,
        };
        let said: Vec<String> = spoken(&model).into_iter().map(|(text, _)| text).collect();
        for wanted in [
            "Profiles",
            "work",
            "Running, pid 42",
            "Claude: 1.2",
            "Data folder: /data/work",
            "Color",
            "Show",
            "5-hour limit: No data yet",
            "Size: 1.2 GB",
            "Claude Code: reading the local sessions…",
            "Settings",
            "Version 0.1.0",
            "Opening work…",
        ] {
            assert!(
                said.iter().any(|text| text == wanted),
                "缺 {wanted:?}：{said:?}"
            );
        }
        // 设置收着的时候：念那一行的摘要和底下那张卡片，不念里面的几行。
        let closed = Model {
            fold: 0.0,
            recent: Some(Recent {
                active: 90,
                prompts: 1,
                sessions: 1,
                projects: 1,
                models: vec![("opus-5-5".to_owned(), 1200)],
                ..Recent::default()
            }),
            ..model.clone()
        };
        let said: Vec<String> = spoken(&closed).into_iter().map(|(text, _)| text).collect();
        for wanted in [
            "Settings: Coral, Border, Label, Menu bar, No shortcut",
            "When you work, by weekday and hour. Top models: opus-5-5 1.20K",
        ] {
            assert!(said.iter().any(|text| text == wanted), "没念 {wanted:?}：{said:?}");
        }
        assert!(said.iter().any(|text| text.starts_with("Claude Code, last 30 days: Active time 1.5 h")));
        assert!(said.iter().any(|text| text.contains("Sessions 1, 1 project;")));
        assert!(!said.iter().any(|text| text == "Color" || text.starts_with("Data folder")));
        // 数出来了、一次都没用过：只念那一句，设置紧跟在矮卡片底下。
        let quiet = Model {
            recent: Some(Recent::default()),
            ..closed.clone()
        };
        let said = spoken(&quiet);
        assert!(said.iter().any(|(text, _)| text == &format!("Claude Code: {QUIET_TEXT}")));
        assert!(!said.iter().any(|(text, _)| text.starts_with("When you work")));
        let row = said
            .iter()
            .find(|(text, _)| text.starts_with("Settings: "))
            .map(|(_, frame)| frame.origin.y);
        assert_eq!(row, Some(QUIET_Y));
        // 两处摆法，开到底都不碰最底下那行字。
        for quiet in [false, true] {
            let open = fold_rect(1.0, quiet);
            assert!(open.origin.y + open.size.height + 8.0 <= FOOT_Y - 26.0);
            assert!(preview_rect(quiet).origin.y > open.origin.y + FOLD_H);
        }
        // 每一段都有地方：读屏的光标要框得住它。
        for (_, frame) in spoken(&model) {
            assert!(frame.size.width > 0.0 && frame.size.height > 0.0);
            assert!(frame.origin.x + frame.size.width <= WIDTH);
        }
        let empty: Vec<String> = spoken(&Model::default())
            .into_iter()
            .map(|(text, _)| text)
            .collect();
        assert!(empty.iter().any(|text| text == EMPTY_TITLE));
        assert!(!empty.iter().any(|text| text.is_empty()));
    }

    #[test]
    fn the_home_folder_is_written_as_a_tilde() {
        let home = Path::new("/Users/me");
        assert_eq!(homely(Path::new("/Users/me/a/b"), Some(home)), "~/a/b");
        assert_eq!(homely(Path::new("/tmp/a"), Some(home)), "/tmp/a");
        assert_eq!(homely(Path::new("/tmp/a"), None), "/tmp/a");
    }

    #[test]
    fn the_version_line_says_when_a_newer_claude_is_waiting() {
        let v = |text: &str| Bundle::Present(Version::parse(text).expect("是版本号"));
        assert_eq!(version_text(&v("1.2"), &v("1.2")), "1.2");
        assert_eq!(version_text(&v("1.2"), &v("1.3")), "1.2 → 1.3 on next open");
        assert_eq!(version_text(&v("1.2"), &Bundle::Missing), "1.2");
        assert!(version_text(&Bundle::Missing, &v("1.3")).starts_with("not cloned"));
    }

    #[test]
    fn every_name_problem_has_words() {
        for error in [
            NameError::Empty,
            NameError::TooLong,
            NameError::BadChar('/'),
            NameError::BadEdge,
            NameError::Reserved,
        ] {
            assert!(!name_problem(error).is_empty());
        }
    }

    #[test]
    fn the_shortcut_row_says_what_is_going_on() {
        let keys = Shortcut::parse("ctrl+opt+1");
        assert_eq!(shortcut_text(None, false), "None");
        assert!(shortcut_text(keys, false).starts_with("⌃⌥1"));
        assert!(shortcut_text(keys, true).starts_with("Press a key"));
        assert_eq!(record_title(None, false), "Record");
        assert_eq!(record_title(keys, false), "Clear");
        assert_eq!(record_title(keys, true), "Cancel");
        assert_eq!(record_title(None, true), "Cancel");
    }

    #[test]
    fn a_key_press_becomes_a_shortcut_only_with_a_real_modifier() {
        let flags = NSEventModifierFlags::Control | NSEventModifierFlags::Option;
        let keys = keys_of(18, flags);
        assert_eq!(Some(keys), Shortcut::parse("ctrl+opt+1"));
        assert!(keys.usable());
        // 光一个字母、只带 shift、不认识的键（53 是 Esc）：都不算。
        assert!(!keys_of(40, NSEventModifierFlags::empty()).usable());
        assert!(!keys_of(40, NSEventModifierFlags::Shift).usable());
        assert!(!keys_of(KEY_ESCAPE, NSEventModifierFlags::Command).usable());
        // 大写锁定之类别的标志位不碍事。
        assert_eq!(keys_of(18, flags | NSEventModifierFlags::CapsLock), keys);
    }
}
