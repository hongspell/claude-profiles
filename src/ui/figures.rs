//! 统计窗口：本机 Claude Code 会话记录里的用量，分三页看。
//!
//!   Overview   这一段用了多少、每天的走势、各个账号和各个模型
//!   Activity   什么时候在干活、同时开几个会话、额度是怎么涨上去的
//!   Projects   各个项目，和最近的会话
//!
//! 数是 [`crate::stats`] 算的，在另一个线程上读文件；这里只管排版和画。整个窗口是一张自己画的视图，
//! 上面那几组可以点的（页签、时间段、看哪个量）也是画出来的，点在哪由 [`hit`] 算。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    NSBackingStoreType, NSBezierPath, NSEvent, NSGraphicsContext, NSResponder, NSTrackingArea,
    NSTrackingAreaOptions, NSView, NSWindow, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{NSObject, NSPoint, NSRect, NSString};

use super::manager::card;
use super::theme::{self, Theme, Weight, middle, rect};
use crate::look::{self, Color};
use crate::profile::{Places, Profile};
use crate::stats::{self, Index, Level, Owner, Period, Range, Report, Sum};

const WIDTH: f64 = 1040.0;
const HEIGHT: f64 = 728.0;
/// 四周留的边。
const EDGE: f64 = 32.0;
const RIGHT: f64 = WIDTH - EDGE;
const WIDE: f64 = WIDTH - 2.0 * EDGE;
/// 卡片之间的空。
const GAP: f64 = 16.0;
/// 卡片里面留的边。
const PAD: f64 = 16.0;
/// 页签那一行，和它下面那道线。
const TAB_Y: f64 = 88.0;
const TAB_GAP: f64 = 28.0;
/// 页签那一行右边的账号：一个多高、之间隔多少。
const CHIP_H: f64 = 26.0;
const CHIP_GAP: f64 = 4.0;
const RULE_Y: f64 = 120.0;
/// 内容从这儿开始。
const TOP: f64 = 140.0;
/// 最上面那排数字卡片。
const TILE_H: f64 = 86.0;
/// 中间那一排。
const MID_Y: f64 = TOP + TILE_H + GAP;
const MID_H: f64 = 252.0;
/// 最下面那一排。
const LOW_Y: f64 = MID_Y + MID_H + GAP;
const LOW_H: f64 = HEIGHT - EDGE - LOW_Y;
/// 时间段那组按钮。
const SPAN_W: f64 = 78.0;
const SPAN_Y: f64 = 30.0;
const SPAN_H: f64 = 30.0;
/// 走势图上“看哪个量”那组按钮。
const PICK_W: f64 = 84.0;
const PICK_H: f64 = 26.0;
/// 活动页：热力图那张卡片多宽。
const HEAT_W: f64 = 640.0;
/// 项目页：左边那张卡片多宽。
const PROJECT_W: f64 = 400.0;
/// 读文件一趟读这么多字节就回来报一次。
const CHUNK: u64 = 1 << 29;
/// 窗口开着的时候，隔这么久重新读一次。
const REFRESH_SECS: u64 = 60;
const TICK_SECS: f64 = 0.4;
/// 不属于哪个 profile 的账号：几个不抢眼、又互相分得开的颜色（灰蓝、灰绿、沙色、灰紫），轮着用。
/// 调色板里的颜色留给 profile。
const OTHERS: [Color; 4] = [
    Color::rgb(0x8d, 0x9c, 0xb4),
    Color::rgb(0x9a, 0xb0, 0x98),
    Color::rgb(0xbb, 0xa8, 0x8a),
    Color::rgb(0xa8, 0x98, 0xb2),
];
/// 看不出是谁的：一个暗的灰。
const UNKNOWN: Color = Color::rgb(0x66, 0x63, 0x5d);

const KEY_LEFT: u16 = 123;
const KEY_RIGHT: u16 = 124;
const KEY_ONE: u16 = 18;
const KEY_TWO: u16 = 19;
const KEY_THREE: u16 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Overview,
    Activity,
    Projects,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Overview, Tab::Activity, Tab::Projects];

    fn title(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Activity => "Activity",
            Tab::Projects => "Projects",
        }
    }
}

/// 走势图画哪个量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Metric {
    #[default]
    Output,
    Input,
    Prompts,
    Active,
}

impl Metric {
    const ALL: [Metric; 4] = [
        Metric::Output,
        Metric::Input,
        Metric::Prompts,
        Metric::Active,
    ];

    fn title(self) -> &'static str {
        match self {
            Metric::Output => "Output",
            Metric::Input => "Input",
            Metric::Prompts => "Prompts",
            Metric::Active => "Time",
        }
    }

    fn of(self, sum: &Sum) -> u64 {
        match self {
            Metric::Output => sum.tokens.output,
            Metric::Input => sum.tokens.input + sum.tokens.cache_write,
            Metric::Prompts => sum.prompts,
            Metric::Active => 0,
        }
    }

    fn show(self, value: u64) -> String {
        match self {
            Metric::Active => stats::span(value),
            _ => stats::compact(value),
        }
    }
}

/// 一家在图上叫什么、什么颜色。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Face {
    name: String,
    color: Color,
}

/// 一个 profile 记下的额度。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Trail {
    face: Face,
    levels: Vec<Level>,
}

/// 一条线上的点：什么时候（毫秒）、百分之几。
type Points = Vec<(u64, u8)>;

/// 窗口里现在该是什么样。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Model {
    tab: Tab,
    period: Period,
    metric: Metric,
    /// 有没有算出来过。
    ready: bool,
    report: Report,
    range: Option<Range>,
    /// 和 `report.owners` 一一对应。
    faces: Vec<Face>,
    /// 只看哪一家的。不选就是全部。
    only: Option<Owner>,
    /// 这一段里一共有哪几家：右上那排可以点的账号。
    everyone: Vec<(Owner, Face)>,
    trails: Vec<Trail>,
    /// 还有多少字节的记录没读。
    left: u64,
    /// 鼠标停在走势图的第几根柱子上。
    hover: Option<usize>,
}

/// 人点了什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    Tab(Tab),
    Period(Period),
    Metric(Metric),
    /// 只看哪一家；`None` 是全部。
    Only(Option<Owner>),
}

// ───────────────────────── 排版 ─────────────────────────

fn tab_rect(index: usize) -> NSRect {
    // 一个挨一个，中间隔一样宽的空：字有多宽就占多宽（照粗的那种字量，选没选中都不挪位置）。
    let font = theme::font(13.0, Weight::Semibold, false);
    let wide = |tab: &Tab| theme::measure(tab.title(), &font).width.ceil();
    let before: f64 = Tab::ALL.iter().take(index).map(|tab| wide(tab) + TAB_GAP).sum();
    let own = Tab::ALL.get(index).map_or(0.0, wide);
    rect(EDGE + before, TAB_Y, own, RULE_Y - TAB_Y)
}

fn period_rect(index: usize) -> NSRect {
    let left = RIGHT - SPAN_W * Period::ALL.len() as f64;
    rect(left + index as f64 * SPAN_W, SPAN_Y, SPAN_W, SPAN_H)
}

fn metric_rect(index: usize) -> NSRect {
    let left = RIGHT - PAD - PICK_W * Metric::ALL.len() as f64;
    rect(left + index as f64 * PICK_W, MID_Y + 10.0, PICK_W, PICK_H)
}

/// 走势图里画柱子的那一块。
fn plot_rect() -> NSRect {
    rect(
        EDGE + PAD + 44.0,
        MID_Y + 58.0,
        WIDE - 2.0 * PAD - 44.0,
        MID_H - 58.0 - 38.0,
    )
}

/// 页签那一行右边的一排账号：头一个是“All”，后面一家一个。从右往左排，排不下的不要。
/// 返回每一个的位置、选了它是只看谁、叫什么、什么颜色。
fn chips(everyone: &[(Owner, Face)]) -> Vec<(NSRect, Option<Owner>, String, Option<Color>)> {
    let font = theme::font(12.0, Weight::Medium, false);
    let mut entries: Vec<(Option<Owner>, String, Option<Color>)> = vec![(None, "All".to_owned(), None)];
    entries.extend(
        everyone
            .iter()
            .map(|(owner, face)| (Some(*owner), middle(&face.name, 18), Some(face.color))),
    );
    let wide = |entry: &(Option<Owner>, String, Option<Color>)| {
        let dot = if entry.2.is_some() { 14.0 } else { 0.0 };
        (theme::measure(&entry.1, &font).width + dot + 22.0).ceil()
    };
    // 页签占掉左边那一截，剩下的地方才是它们的。
    let last_tab = tab_rect(Tab::ALL.len() - 1);
    let room = RIGHT - (last_tab.origin.x + last_tab.size.width + 40.0);
    let mut total = 0.0;
    let mut kept = 0;
    for entry in &entries {
        let next = total + wide(entry) + if kept > 0 { CHIP_GAP } else { 0.0 };
        if next > room {
            break;
        }
        total = next;
        kept += 1;
    }
    let mut x = RIGHT - total;
    entries
        .into_iter()
        .take(kept)
        .map(|entry| {
            let frame = rect(x, TAB_Y - 1.0, wide(&entry), CHIP_H);
            x += frame.size.width + CHIP_GAP;
            (frame, entry.0, entry.1, entry.2)
        })
        .collect()
}

fn inside(area: NSRect, at: NSPoint) -> bool {
    at.x >= area.origin.x
        && at.x < area.origin.x + area.size.width
        && at.y >= area.origin.y
        && at.y < area.origin.y + area.size.height
}

/// 点在哪一个能点的东西上。
fn hit(tab: Tab, everyone: &[(Owner, Face)], at: NSPoint) -> Option<Pick> {
    if let Some((_, only, ..)) = chips(everyone).into_iter().find(|(frame, ..)| inside(*frame, at)) {
        return Some(Pick::Only(only));
    }
    let found = |count: usize, frame: fn(usize) -> NSRect| {
        (0..count).find(|index| inside(frame(*index), at))
    };
    if let Some(index) = found(Tab::ALL.len(), tab_rect) {
        return Some(Pick::Tab(Tab::ALL[index]));
    }
    if let Some(index) = found(Period::ALL.len(), period_rect) {
        return Some(Pick::Period(Period::ALL[index]));
    }
    if tab == Tab::Overview
        && let Some(index) = found(Metric::ALL.len(), metric_rect)
    {
        return Some(Pick::Metric(Metric::ALL[index]));
    }
    None
}

/// 鼠标在走势图的第几根柱子上。
fn bar_at(count: usize, at: NSPoint) -> Option<usize> {
    let plot = plot_rect();
    if count == 0 || !inside(theme::inset(plot, -6.0), at) {
        return None;
    }
    let index = ((at.x - plot.origin.x) / plot.size.width * count as f64).floor();
    (index >= 0.0 && (index as usize) < count).then_some(index as usize)
}

/// 纵轴的顶：不小于 `max` 的一个整齐的数（1、1.5、2、3、4、5、6、8 乘上十的几次方）。
fn ceiling(max: u64) -> u64 {
    let mut step = 1u64;
    loop {
        // 十分之几的那几档要整除才用（个位数的时候没有 1.5）。
        for tenths in [10, 15, 20, 30, 40, 50, 60, 80] {
            let top = step.saturating_mul(tenths) / 10;
            if step.saturating_mul(tenths) % 10 == 0 && top >= max.max(1) {
                return top;
            }
        }
        step = step.saturating_mul(10);
    }
}

/// 刻度上的数不要多余的零：`2.00M` 写成 `2M`，`1.50M` 写成 `1.5M`。
fn tidy(shown: &str) -> String {
    let split = shown.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(shown.len());
    let (digits, unit) = shown.split_at(split);
    let digits = if digits.contains('.') {
        digits.trim_end_matches('0').trim_end_matches('.')
    } else {
        digits
    };
    format!("{digits}{unit}")
}

/// 每隔几根柱子写一个日期：最多写八九个。
fn label_step(count: usize) -> usize {
    count.div_ceil(9).max(1)
}

// ───────────────────────── 写什么 ─────────────────────────

/// 最上面那排卡片：小标题、大数、下面一行小字。
fn tiles(model: &Model) -> Vec<(&'static str, String, String)> {
    let report = &model.report;
    let total = &report.total;
    let share = |part: u64, whole: u64| (part * 100).checked_div(whole).unwrap_or(0);
    match model.tab {
        Tab::Overview => vec![
            (
                "Prompts",
                stats::grouped(total.prompts),
                stats::counted(total.replies, "reply", "replies"),
            ),
            (
                "Sessions",
                stats::grouped(total.sessions),
                stats::counted(report.projects.len() as u64, "project", "projects"),
            ),
            (
                "Output",
                stats::compact(total.tokens.output),
                "tokens written".to_owned(),
            ),
            (
                "Input",
                stats::compact(total.tokens.input + total.tokens.cache_write),
                "new tokens read".to_owned(),
            ),
            (
                "Cache read",
                stats::compact(total.tokens.cache_read),
                total
                    .tokens
                    .cache_hit()
                    .map_or_else(String::new, |hit| format!("{hit}% of all input")),
            ),
            (
                "Active time",
                stats::span(report.active),
                format!("{}% in parallel", share(report.parallel, report.active)),
            ),
        ],
        Tab::Activity => {
            let busiest = (0..7)
                .flat_map(|day| (0..24).map(move |hour| (day, hour)))
                .max_by_key(|(day, hour)| (report.heat[*day][*hour], 7 - day, 24 - hour))
                .filter(|(day, hour)| report.heat[*day][*hour] > 0);
            vec![
                (
                    "Active time",
                    stats::span(report.active),
                    "at least one session in hand".to_owned(),
                ),
                (
                    "In parallel",
                    format!("{}%", share(report.parallel, report.active)),
                    format!("{} with two or more", stats::span(report.parallel)),
                ),
                (
                    "Peak",
                    report.peak.to_string(),
                    "sessions at the same time".to_owned(),
                ),
                (
                    "Busiest hour",
                    busiest.map_or_else(
                        || "–".to_owned(),
                        |(day, hour)| format!("{} {hour:02}:00", stats::WEEKDAYS[day]),
                    ),
                    busiest.map_or_else(String::new, |(day, hour)| {
                        format!("{} in this period", stats::span(u64::from(report.heat[day][hour])))
                    }),
                ),
            ]
        }
        Tab::Projects => Vec::new(),
    }
}

/// 列表里的一行：前面的圆点、名字、条有多长（0 到 1）、右边两个数。
#[derive(Debug, Clone, PartialEq)]
struct Line {
    dot: Option<Color>,
    name: String,
    share: f64,
    value: String,
    extra: String,
}

fn part(value: u64, max: u64) -> f64 {
    if max == 0 {
        0.0
    } else {
        value as f64 / max as f64
    }
}

fn account_lines(model: &Model) -> Vec<Line> {
    let owners = &model.report.owners;
    let max = owners.iter().map(|(_, sum)| sum.tokens.output).max().unwrap_or(0);
    owners
        .iter()
        .zip(&model.faces)
        .map(|((_, sum), face)| Line {
            dot: Some(face.color),
            name: middle(&face.name, 16),
            share: part(sum.tokens.output, max),
            value: stats::compact(sum.tokens.output),
            extra: stats::counted(sum.prompts, "prompt", "prompts"),
        })
        .collect()
}

fn model_lines(model: &Model) -> Vec<Line> {
    let models = &model.report.models;
    let max = models.iter().map(|(_, sum)| sum.tokens.output).max().unwrap_or(0);
    models
        .iter()
        .map(|(name, sum)| Line {
            dot: None,
            name: middle(name.strip_prefix("claude-").unwrap_or(name), 18),
            share: part(sum.tokens.output, max),
            value: stats::compact(sum.tokens.output),
            extra: stats::counted(sum.replies, "reply", "replies"),
        })
        .collect()
}

fn project_lines(model: &Model) -> Vec<Line> {
    let projects = &model.report.projects;
    let max = projects.iter().map(|project| project.sum.tokens.output).max().unwrap_or(0);
    projects
        .iter()
        .map(|project| Line {
            dot: None,
            name: middle(&project.name, 20),
            share: part(project.sum.tokens.output, max),
            value: stats::compact(project.sum.tokens.output),
            extra: stats::span(project.sum.minutes),
        })
        .collect()
}

fn depth_lines(model: &Model) -> Vec<Line> {
    let depth = model.report.depth;
    let max = depth.iter().copied().max().unwrap_or(0);
    ["1 session", "2 sessions", "3 sessions", "4 or more"]
        .iter()
        .zip(depth)
        .map(|(name, minutes)| Line {
            dot: None,
            name: (*name).to_owned(),
            share: part(minutes, max),
            value: stats::span(minutes),
            extra: String::new(),
        })
        .collect()
}

/// 标题下面那行小字：看的是哪几天；还在读就说还剩多少。
fn subtitle(model: &Model) -> String {
    if model.left > 0 {
        return format!(
            "Reading session records… {:.1} GB to go",
            model.left as f64 / f64::from(1 << 30)
        );
    }
    let Some(range) = model.range.filter(|_| model.ready) else {
        return "Reading session records…".to_owned();
    };
    let first = range.from_s as i64 + range.zone_s;
    let last = range.to_s as i64 + range.zone_s - 1;
    let days = if stats::day_text(first) == stats::day_text(last) {
        format!("{} {}", stats::WEEKDAYS[stats::weekday(first)], stats::day_text(first))
    } else {
        format!("{} – {}", stats::day_text(first), stats::day_text(last))
    };
    format!("{days}  ·  Claude Code sessions on this Mac")
}

/// 报给辅助功能的字：标题、那排卡片、各个列表。
fn spoken(model: &Model) -> Vec<(String, NSRect)> {
    let mut said = vec![
        ("Statistics".to_owned(), rect(EDGE, 28.0, 300.0, 32.0)),
        (subtitle(model), rect(EDGE, 62.0, 500.0, 16.0)),
    ];
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let chosen = if *tab == model.tab { ", selected" } else { "" };
        said.push((format!("{} page{chosen}", tab.title()), tab_rect(index)));
    }
    for (index, period) in Period::ALL.iter().enumerate() {
        let chosen = if *period == model.period { ", selected" } else { "" };
        said.push((format!("{}{chosen}", period.title()), period_rect(index)));
    }
    for (frame, only, name, _) in chips(&model.everyone) {
        let chosen = if only == model.only { ", selected" } else { "" };
        said.push((format!("Account {name}{chosen}"), frame));
    }
    let shown = tiles(model);
    for (index, (caption, value, note)) in shown.iter().enumerate() {
        said.push((format!("{caption}: {value}, {note}"), tile_rect(index, shown.len())));
    }
    let lists: Vec<(&str, NSRect, Vec<Line>)> = match model.tab {
        Tab::Overview => vec![
            ("Accounts", low_rect(0), account_lines(model)),
            ("Models", low_rect(1), model_lines(model)),
        ],
        Tab::Activity => vec![("Sessions at once", depth_rect(), depth_lines(model))],
        Tab::Projects => vec![("Projects", projects_rect(), project_lines(model))],
    };
    for (title, area, lines) in lists {
        for line in lines {
            said.push((format!("{title}: {}, {} {}", line.name, line.value, line.extra), area));
        }
    }
    said
}

fn tile_rect(index: usize, count: usize) -> NSRect {
    let gap = 12.0;
    let wide = (WIDE - gap * (count as f64 - 1.0)) / count as f64;
    rect(EDGE + index as f64 * (wide + gap), TOP, wide, TILE_H)
}

/// 最下面那一排的左、右两张卡片。
fn low_rect(index: usize) -> NSRect {
    let wide = (WIDE - GAP) / 2.0;
    rect(EDGE + index as f64 * (wide + GAP), LOW_Y, wide, LOW_H)
}

fn depth_rect() -> NSRect {
    rect(EDGE + HEAT_W + GAP, MID_Y, WIDE - HEAT_W - GAP, MID_H)
}

fn projects_rect() -> NSRect {
    rect(EDGE, TOP, PROJECT_W, HEIGHT - EDGE - TOP)
}

// ───────────────────────── 画 ─────────────────────────

fn body(size: f64, weight: Weight) -> Retained<objc2_app_kit::NSFont> {
    theme::font(size, weight, false)
}

/// 靠右写：`x` 是字的右边。
pub(super) fn write_right(text: &str, x: f64, y: f64, font: &objc2_app_kit::NSFont, color: &objc2_app_kit::NSColor) {
    theme::write(text, x - theme::measure(text, font).width, y, font, color);
}

/// 一张卡片左上角的小标题，和右上角的一句说明。
pub(super) fn heading(theme: &Theme, area: NSRect, title: &str, note: &str) {
    theme::write(
        title,
        area.origin.x + PAD,
        area.origin.y + 14.0,
        &body(12.0, Weight::Medium),
        &theme.secondary(),
    );
    write_right(
        note,
        area.origin.x + area.size.width - PAD,
        area.origin.y + 14.5,
        &body(11.0, Weight::Regular),
        &theme.tertiary(),
    );
}

/// 一组连在一起的选项：一条槽，选中的那一格浮起来。
fn segments(theme: &Theme, frames: &[NSRect], titles: &[&str], chosen: usize, size: f64) {
    let (Some(first), Some(last)) = (frames.first(), frames.last()) else {
        return;
    };
    let whole = rect(
        first.origin.x,
        first.origin.y,
        last.origin.x + last.size.width - first.origin.x,
        first.size.height,
    );
    theme.well().setFill();
    theme::rounded(whole, whole.size.height / 2.0).fill();
    for (index, (frame, title)) in frames.iter().zip(titles).enumerate() {
        let on = index == chosen;
        if on {
            let knob = theme::inset(*frame, 2.5);
            let path = theme::rounded(knob, knob.size.height / 2.0);
            theme::with_shadow(0.18, 2.0, 1.0, || {
                theme.raised().setFill();
                path.fill();
            });
            path.setLineWidth(1.0);
            theme.hairline().setStroke();
            path.stroke();
        }
        let font = body(size, if on { Weight::Medium } else { Weight::Regular });
        let high = theme::measure(title, &font).height;
        let line = rect(
            frame.origin.x,
            frame.origin.y + (frame.size.height - high) / 2.0 - 0.5,
            frame.size.width,
            high,
        );
        let ink = if on { theme.text() } else { theme.secondary() };
        theme::write_centered(title, line, &font, &ink);
    }
}

/// 一张列表卡片。`step` 是行距，`extra_w` 是最右边那一栏多宽，`name_w` 是名字那一栏多宽。
fn draw_list(theme: &Theme, area: NSRect, lines: &[Line], step: f64, name_w: f64, extra_w: f64) {
    let (x, wide) = (area.origin.x + PAD, area.size.width - 2.0 * PAD);
    // 行距大的列表（一行一条记录的那种）行与行之间画一道线，头一行也往下让一点。
    let ruled = step >= 36.0;
    let start = if ruled { 50.0 } else { 44.0 };
    let room = ((area.size.height - start) / step).floor().max(0.0) as usize;
    for (index, line) in lines.iter().take(room).enumerate() {
        let y = area.origin.y + start + index as f64 * step;
        if ruled && index > 0 {
            theme.hairline().setFill();
            NSBezierPath::fillRect(rect(x, y - 11.0, wide, 1.0));
        }
        let mut name_x = x;
        if let Some(color) = line.dot {
            theme.tone(color).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(x, y + 4.0, 9.0, 9.0)).fill();
            name_x += 17.0;
        }
        theme::write(&line.name, name_x, y, &body(13.0, Weight::Medium), &theme.text());
        let value_right = x + wide - extra_w;
        let track = rect(x + name_w, y + 6.0, value_right - 64.0 - (x + name_w), 5.0);
        if track.size.width > 12.0 {
            theme.track().setFill();
            theme::rounded(track, 2.5).fill();
            let lit = (track.size.width * line.share).max(if line.share > 0.0 { 5.0 } else { 0.0 });
            match line.dot {
                Some(color) => theme.tone(color),
                None => theme.secondary(),
            }
            .setFill();
            theme::rounded(rect(track.origin.x, track.origin.y, lit, 5.0), 2.5).fill();
        }
        write_right(
            &line.value,
            value_right,
            y + 0.5,
            &theme::digits(12.5, Weight::Medium),
            &theme.text(),
        );
        write_right(
            &line.extra,
            x + wide,
            y + 1.5,
            &theme::digits(11.5, Weight::Regular),
            &theme.tertiary(),
        );
    }
    if lines.is_empty() {
        theme::write(
            "Nothing in this period",
            x,
            area.origin.y + 44.0,
            &body(12.0, Weight::Regular),
            &theme.tertiary(),
        );
    }
}

/// 三道横线和左边的刻度：0、一半、顶。
fn grid(theme: &Theme, plot: NSRect, labels: [&str; 3]) {
    for (index, label) in labels.iter().enumerate() {
        let y = plot.origin.y + plot.size.height * (1.0 - index as f64 / 2.0);
        theme.hairline().setFill();
        NSBezierPath::fillRect(rect(plot.origin.x, y.floor(), plot.size.width, 1.0));
        write_right(
            label,
            plot.origin.x - 10.0,
            y - 7.0,
            &theme::digits(10.5, Weight::Regular),
            &theme.tertiary(),
        );
    }
}

fn draw_trend(theme: &Theme, model: &Model) {
    let area = rect(EDGE, MID_Y, WIDE, MID_H);
    card(theme, area);
    heading(theme, area, "Trend", "");
    let frames: Vec<NSRect> = (0..Metric::ALL.len()).map(metric_rect).collect();
    let titles: Vec<&str> = Metric::ALL.iter().map(|metric| metric.title()).collect();
    let chosen = Metric::ALL.iter().position(|metric| *metric == model.metric).unwrap_or(0);
    segments(theme, &frames, &titles, chosen, 11.5);

    let metric = model.metric;
    let bars = &model.report.bars;
    // 每根柱子从下往上是哪几家、各多少。看时长的时候只有一段。
    let stacks: Vec<Vec<(usize, u64)>> = bars
        .iter()
        .map(|bar| match metric {
            Metric::Active => vec![(usize::MAX, bar.active)],
            _ => bar
                .by_owner
                .iter()
                .enumerate()
                .map(|(owner, sum)| (owner, metric.of(sum)))
                .filter(|(_, value)| *value > 0)
                .collect(),
        })
        .collect();
    let totals: Vec<u64> = stacks
        .iter()
        .map(|stack| stack.iter().map(|(_, value)| value).sum())
        .collect();

    // 图例：这一段里有数的那几家。
    if metric != Metric::Active {
        let mut x = area.origin.x + PAD + 58.0;
        let small = body(11.5, Weight::Regular);
        for (owner, face) in model.faces.iter().enumerate() {
            let used = stacks.iter().flatten().any(|(index, _)| *index == owner);
            let wide = theme::measure(&face.name, &small).width;
            if !used || x + wide + 30.0 > frames[0].origin.x {
                continue;
            }
            theme.tone(face.color).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(x, area.origin.y + 18.5, 8.0, 8.0)).fill();
            theme::write(&face.name, x + 13.0, area.origin.y + 14.5, &small, &theme.secondary());
            x += wide + 31.0;
        }
    }

    let plot = plot_rect();
    let top = ceiling(totals.iter().copied().max().unwrap_or(0));
    grid(
        theme,
        plot,
        ["0", &tidy(&metric.show(top / 2)), &tidy(&metric.show(top))],
    );
    let count = bars.len().max(1) as f64;
    let slot = plot.size.width / count;
    let thick = (slot * 0.62).clamp(2.0, 30.0);
    let step = label_step(bars.len());
    let hourly = model.range.is_some_and(|range| range.bar_s == 3600);
    for (index, (bar, stack)) in bars.iter().zip(&stacks).enumerate() {
        let x = plot.origin.x + slot * index as f64 + (slot - thick) / 2.0;
        let dim = model.hover.is_some_and(|hover| hover != index);
        let alpha = if dim { 0.4 } else { 1.0 };
        let high = (plot.size.height * part(totals[index], top)).max(0.0);
        let bottom = plot.origin.y + plot.size.height;
        if high < 1.0 {
            // 没数的那一格也留一个小墩子：看得出这里有一格。
            theme.track().setFill();
            theme::rounded(rect(x, bottom - 2.0, thick, 2.0), 1.0).fill();
        } else {
            let whole = rect(x, bottom - high.max(3.0), thick, high.max(3.0));
            let context = NSGraphicsContext::currentContext();
            if let Some(context) = &context {
                context.saveGraphicsState();
            }
            theme::rounded(whole, (thick / 2.0).min(3.5)).addClip();
            let mut y = bottom;
            for (owner, value) in stack {
                let piece = whole.size.height * part(*value, totals[index]);
                let ink = match model.faces.get(*owner) {
                    Some(face) => theme.tone(face.color),
                    None => theme.secondary(),
                };
                ink.colorWithAlphaComponent(alpha).setFill();
                // 两段之间留一道缝。
                NSBezierPath::fillRect(rect(x, y - piece, thick, (piece - 1.0).max(1.0)));
                y -= piece;
            }
            if let Some(context) = &context {
                context.restoreGraphicsState();
            }
        }
        if index % step == 0 {
            let label = if hourly {
                format!("{:02}", bar.local_s.rem_euclid(86_400) / 3600)
            } else {
                stats::day_text(bar.local_s)
            };
            let font = theme::digits(10.5, Weight::Regular);
            let wide = theme::measure(&label, &font).width;
            theme::write(&label, x + thick / 2.0 - wide / 2.0, bottom + 9.0, &font, &theme.tertiary());
        }
    }

    // 鼠标停着的那一根：上面浮一个小签，写是哪天、多少。
    if let Some((index, bar)) = model.hover.and_then(|index| Some((index, bars.get(index)?))) {
        let when = if hourly {
            format!("{}:00", stats::clock_text(bar.local_s).split(':').next().unwrap_or("00"))
        } else {
            format!(
                "{} {}",
                stats::WEEKDAYS[stats::weekday(bar.local_s)],
                stats::day_text(bar.local_s)
            )
        };
        let text = format!("{when}  ·  {}", metric.show(totals[index]));
        let font = theme::digits(11.5, Weight::Medium);
        let wide = theme::measure(&text, &font).width + 20.0;
        let high = plot.size.height * part(totals[index], top);
        let middle_x = plot.origin.x + slot * (index as f64 + 0.5);
        let x = (middle_x - wide / 2.0).clamp(plot.origin.x, plot.origin.x + plot.size.width - wide);
        let y = (plot.origin.y + plot.size.height - high - 30.0).max(plot.origin.y - 26.0);
        let chip = theme::rounded(rect(x, y, wide, 22.0), 11.0);
        theme::with_shadow(0.25, 6.0, 2.0, || {
            theme.raised().setFill();
            chip.fill();
        });
        chip.setLineWidth(1.0);
        theme.hairline().setStroke();
        chip.stroke();
        theme::write(&text, x + 10.0, y + 3.5, &font, &theme.text());
    }
}

fn draw_heat(theme: &Theme, model: &Model) {
    let area = rect(EDGE, MID_Y, HEAT_W, MID_H);
    card(theme, area);
    heading(theme, area, "When you work", "minutes in hand, by hour");
    let step_x = (HEAT_W - 2.0 * PAD - 38.0) / 24.0;
    heat_grid(
        theme,
        theme::ACCENT,
        &model.report.heat,
        area.origin.x + PAD,
        area.origin.y + 46.0,
        step_x,
        25.0,
    );
}

/// 一周七行、一天二十四格的热力图：左边是星期几，底下每三个钟点标一个。
/// `x` 是星期几那一列的左边，格子从它右边 38 开始。管理窗口的首页也画这个。
pub(super) fn heat_grid(
    theme: &Theme,
    tint: Color,
    heat: &[[u32; 24]; 7],
    x: f64,
    top: f64,
    step_x: f64,
    step_y: f64,
) {
    let max = heat.iter().flatten().copied().max().unwrap_or(0);
    let left = x + 38.0;
    let small = theme::digits(10.5, Weight::Regular);
    for (day, hours) in heat.iter().enumerate() {
        let y = top + day as f64 * step_y;
        theme::write(
            stats::WEEKDAYS[day],
            x,
            y + (step_y - 3.0 - 13.0) / 2.0,
            &small,
            &theme.tertiary(),
        );
        for (hour, minutes) in hours.iter().enumerate() {
            let cell = rect(left + hour as f64 * step_x, y, step_x - 3.0, step_y - 3.0);
            if *minutes == 0 {
                theme.track().setFill();
            } else {
                // 开方：用得少的钟点也看得出来。
                let level = (f64::from(*minutes) / f64::from(max.max(1))).sqrt();
                theme.tone(tint).colorWithAlphaComponent(0.16 + 0.84 * level).setFill();
            }
            theme::rounded(cell, (step_y.min(step_x) / 5.0).min(4.0)).fill();
        }
    }
    for hour in (0..24).step_by(3) {
        theme::write(
            &format!("{hour:02}"),
            left + hour as f64 * step_x,
            top + 7.0 * step_y + 3.0,
            &small,
            &theme.tertiary(),
        );
    }
}

fn draw_limits(theme: &Theme, model: &Model) {
    let area = rect(EDGE, LOW_Y, WIDE, LOW_H);
    card(theme, area);
    heading(theme, area, "Plan limits", "strong line weekly  ·  faint line 5-hour");
    let small = body(11.5, Weight::Regular);
    let mut x = area.origin.x + PAD + 86.0;
    for trail in &model.trails {
        theme.tone(trail.face.color).setFill();
        NSBezierPath::bezierPathWithOvalInRect(rect(x, area.origin.y + 18.5, 8.0, 8.0)).fill();
        theme::write(&trail.face.name, x + 13.0, area.origin.y + 14.5, &small, &theme.secondary());
        x += theme::measure(&trail.face.name, &small).width + 31.0;
    }
    let plot = rect(
        area.origin.x + PAD + 44.0,
        area.origin.y + 50.0,
        WIDE - 2.0 * PAD - 44.0,
        LOW_H - 50.0 - 34.0,
    );
    grid(theme, plot, ["0", "50", "100%"]);
    let Some(range) = model.range else {
        return;
    };
    let (from, to) = (range.from_s as f64 * 1000.0, range.to_s as f64 * 1000.0);
    let place = |at_ms: u64, percent: u8| {
        NSPoint::new(
            plot.origin.x + plot.size.width * ((at_ms as f64 - from) / (to - from)).clamp(0.0, 1.0),
            plot.origin.y + plot.size.height * (1.0 - f64::from(percent.min(100)) / 100.0),
        )
    };
    let mut drawn = false;
    for trail in &model.trails {
        let ink = theme.tone(trail.face.color);
        let series: [(Points, f64, f64); 2] = [
            (
                trail.levels.iter().filter_map(|(at, five, _)| Some((*at, (*five)?))).collect(),
                1.0,
                0.3,
            ),
            (
                trail.levels.iter().filter_map(|(at, _, week)| Some((*at, (*week)?))).collect(),
                1.8,
                1.0,
            ),
        ];
        for (points, thick, alpha) in series {
            let Some((first_at, first)) = points.first().copied() else {
                continue;
            };
            drawn = true;
            let path = NSBezierPath::bezierPath();
            path.moveToPoint(place(first_at, first));
            let mut before = first;
            for (at, percent) in points.iter().skip(1) {
                // 一级一级的台阶：两次采样之间，数是不动的。
                path.lineToPoint(place(*at, before));
                path.lineToPoint(place(*at, *percent));
                before = *percent;
            }
            path.setLineWidth(thick);
            ink.colorWithAlphaComponent(alpha).setStroke();
            path.stroke();
            if let Some((at, percent)) = points.last() {
                let end = place(*at, *percent);
                ink.colorWithAlphaComponent(alpha).setFill();
                NSBezierPath::bezierPathWithOvalInRect(rect(end.x - 2.5, end.y - 2.5, 5.0, 5.0)).fill();
            }
        }
    }
    if !drawn {
        let font = body(12.0, Weight::Regular);
        let text = "Recorded from now on, while a profile is open";
        let wide = theme::measure(text, &font).width;
        theme::write(
            text,
            plot.origin.x + (plot.size.width - wide) / 2.0,
            plot.origin.y + plot.size.height / 2.0 - 8.0,
            &font,
            &theme.tertiary(),
        );
    }
    let font = theme::digits(10.5, Weight::Regular);
    let bottom = plot.origin.y + plot.size.height + 9.0;
    theme::write(
        &stats::day_text(range.from_s as i64 + range.zone_s),
        plot.origin.x,
        bottom,
        &font,
        &theme.tertiary(),
    );
    write_right(
        &stats::day_text(range.to_s as i64 + range.zone_s - 1),
        plot.origin.x + plot.size.width,
        bottom,
        &font,
        &theme.tertiary(),
    );
}

fn draw_sessions(theme: &Theme, model: &Model) {
    let left = EDGE + PROJECT_W + GAP;
    let area = rect(left, TOP, RIGHT - left, HEIGHT - EDGE - TOP);
    card(theme, area);
    heading(theme, area, "Recent sessions", "");
    let (x, right) = (area.origin.x + PAD, area.origin.x + area.size.width - PAD);
    // 右边四栏的右沿：什么时候、在手多久、说了几句、写了多少。
    let columns = [right - 206.0, right - 132.0, right - 70.0, right];
    let caption = body(11.0, Weight::Regular);
    for (title, at) in ["last active", "in hand", "prompts", "output"].iter().zip(columns) {
        write_right(title, at, area.origin.y + 14.5, &caption, &theme.tertiary());
    }
    let step = 38.0;
    let room = ((area.size.height - 50.0) / step).floor() as usize;
    let zone = model.range.map_or(0, |range| range.zone_s);
    for (index, session) in model.report.sessions.iter().take(room).enumerate() {
        let y = area.origin.y + 50.0 + index as f64 * step;
        if index > 0 {
            theme.hairline().setFill();
            NSBezierPath::fillRect(rect(x, y - 11.0, right - x, 1.0));
        }
        let color = model.faces.get(session.owner).map_or(UNKNOWN, |face| face.color);
        theme.tone(color).setFill();
        NSBezierPath::bezierPathWithOvalInRect(rect(x, y + 4.0, 9.0, 9.0)).fill();
        let strong = body(13.0, Weight::Medium);
        let name = middle(&session.project, 22);
        theme::write(&name, x + 17.0, y, &strong, &theme.text());
        let after = x + 17.0 + theme::measure(&name, &strong).width + 10.0;
        // 分支名写在名字后面，写得下多少写多少。
        let faint = theme::mono(11.0, Weight::Regular);
        let room_for = ((columns[0] - 96.0 - after) / 6.7).floor();
        if room_for >= 6.0 && !session.branch.is_empty() {
            theme::write(
                &middle(&session.branch, room_for as usize),
                after,
                y + 2.0,
                &faint,
                &theme.tertiary(),
            );
        }
        let local = session.last_s as i64 + zone;
        let digits = theme::digits(12.0, Weight::Regular);
        write_right(
            &format!("{} {}", stats::day_text(local), stats::clock_text(local)),
            columns[0],
            y + 1.0,
            &digits,
            &theme.secondary(),
        );
        write_right(&stats::span(session.sum.minutes), columns[1], y + 1.0, &digits, &theme.secondary());
        write_right(&stats::grouped(session.sum.prompts), columns[2], y + 1.0, &digits, &theme.secondary());
        write_right(
            &stats::compact(session.sum.tokens.output),
            columns[3],
            y + 0.5,
            &theme::digits(12.5, Weight::Medium),
            &theme.text(),
        );
    }
    if model.report.sessions.is_empty() {
        theme::write(
            "Nothing in this period",
            x,
            area.origin.y + 50.0,
            &body(12.0, Weight::Regular),
            &theme.tertiary(),
        );
    }
}

fn draw(view: &NSView, model: &Model) {
    let theme = Theme::of(view);
    theme.surface().setFill();
    NSBezierPath::fillRect(rect(0.0, 0.0, WIDTH, HEIGHT));

    // 头：标题、看的是哪几天；右边选时间段。
    theme::write_tracked(
        "Statistics",
        EDGE,
        26.0,
        &body(24.0, Weight::Semibold),
        &theme.text(),
        -0.72,
    );
    theme::write(
        &subtitle(model),
        EDGE + 1.0,
        61.0,
        &body(12.0, Weight::Regular),
        &theme.tertiary(),
    );
    let frames: Vec<NSRect> = (0..Period::ALL.len()).map(period_rect).collect();
    let titles: Vec<&str> = Period::ALL.iter().map(|period| period.title()).collect();
    let chosen = Period::ALL.iter().position(|period| *period == model.period).unwrap_or(0);
    segments(&theme, &frames, &titles, chosen, 12.0);

    // 页签：字，选中的那个下面一道粗线，压在通栏的细线上。
    theme.hairline().setFill();
    NSBezierPath::fillRect(rect(EDGE, RULE_Y, WIDE, 1.0));
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let on = *tab == model.tab;
        let font = body(13.0, if on { Weight::Semibold } else { Weight::Regular });
        let ink = if on { theme.text() } else { theme.secondary() };
        let frame = tab_rect(index);
        theme::write(tab.title(), frame.origin.x, frame.origin.y + 6.0, &font, &ink);
        if on {
            let wide = theme::measure(tab.title(), &font).width;
            theme.text().setFill();
            theme::rounded(rect(frame.origin.x, RULE_Y - 1.0, wide, 2.0), 1.0).fill();
        }
    }

    // 右边：看全部，还是只看哪个账号。
    for (frame, only, name, color) in chips(&model.everyone) {
        let on = only == model.only;
        if on {
            let path = theme::rounded(frame, CHIP_H / 2.0);
            theme.raised().setFill();
            path.fill();
            path.setLineWidth(1.0);
            theme.hairline().setStroke();
            path.stroke();
        }
        let font = body(12.0, Weight::Medium);
        let mut x = frame.origin.x + 11.0;
        if let Some(color) = color {
            theme.tone(color).setFill();
            NSBezierPath::bezierPathWithOvalInRect(rect(x, frame.origin.y + 9.0, 8.0, 8.0)).fill();
            x += 14.0;
        }
        let ink = if on { theme.text() } else { theme.secondary() };
        theme::write(&name, x, frame.origin.y + 5.0, &font, &ink);
    }

    let shown = tiles(model);
    for (index, (caption, value, note)) in shown.iter().enumerate() {
        let area = tile_rect(index, shown.len());
        card(&theme, area);
        let (x, y) = (area.origin.x + 14.0, area.origin.y);
        theme::write(caption, x, y + 12.0, &body(11.5, Weight::Medium), &theme.secondary());
        theme::write_tracked(
            value,
            x - 1.0,
            y + 29.0,
            &theme::digits(23.0, Weight::Semibold),
            &theme.text(),
            -0.6,
        );
        theme::write(note, x, y + 62.0, &body(11.0, Weight::Regular), &theme.tertiary());
    }

    match model.tab {
        Tab::Overview => {
            draw_trend(&theme, model);
            for (index, (title, note, lines)) in [
                ("Accounts", "output tokens", account_lines(model)),
                ("Models", "output tokens", model_lines(model)),
            ]
            .into_iter()
            .enumerate()
            {
                let area = low_rect(index);
                card(&theme, area);
                heading(&theme, area, title, note);
                draw_list(&theme, area, &lines, 27.0, 150.0, 96.0);
            }
        }
        Tab::Activity => {
            draw_heat(&theme, model);
            let area = depth_rect();
            card(&theme, area);
            heading(&theme, area, "Sessions at once", "time in hand");
            draw_list(&theme, area, &depth_lines(model), 34.0, 104.0, 0.0);
            draw_limits(&theme, model);
        }
        Tab::Projects => {
            let area = projects_rect();
            card(&theme, area);
            heading(&theme, area, "Projects", "output  ·  in hand");
            draw_list(&theme, area, &project_lines(model), 38.0, 170.0, 66.0);
            draw_sessions(&theme, model);
        }
    }
}

// ───────────────────────── 视图 ─────────────────────────

type Slot = Rc<RefCell<Option<Rc<dyn Fn(Pick)>>>>;

struct SheetIvars {
    model: RefCell<Model>,
    slot: Slot,
}

define_class!(
    // SAFETY: NSView 可以被子类化；这个类只多了画图、收鼠标和键盘的方法，不实现 `Drop`。
    #[unsafe(super(NSView, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = SheetIvars]
    struct Sheet;

    impl Sheet {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty: NSRect) {
            draw(self, &self.ivars().model.borrow());
        }

        // 原点在左上角、y 往下长：从上往下排东西好算。
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        // 窗口不在前面的时候点它，这一下也算数：不用先点一下把窗口叫到前面、再点一下才换页。
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            let pick = {
                let model = self.ivars().model.borrow();
                hit(model.tab, &model.everyone, at)
            };
            if let Some(pick) = pick {
                self.send(pick);
            }
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let at = self.convertPoint_fromView(event.locationInWindow(), None);
            self.point(Some(at));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.point(None);
        }

        // 1、2、3 换页，左右方向键换时间段。
        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let period = self.ivars().model.borrow().period;
            let at = Period::ALL.iter().position(|known| *known == period).unwrap_or(0);
            let pick = match event.keyCode() {
                KEY_ONE => Pick::Tab(Tab::Overview),
                KEY_TWO => Pick::Tab(Tab::Activity),
                KEY_THREE => Pick::Tab(Tab::Projects),
                KEY_LEFT if at > 0 => Pick::Period(Period::ALL[at - 1]),
                KEY_RIGHT if at + 1 < Period::ALL.len() => Pick::Period(Period::ALL[at + 1]),
                // SAFETY: 转给父类的同名方法，参数是同一个事件对象。
                _ => return unsafe { msg_send![super(self), keyDown: event] },
            };
            self.send(pick);
        }
    }
);

impl Sheet {
    fn new(mtm: MainThreadMarker, slot: Slot) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(SheetIvars {
            model: RefCell::new(Model::default()),
            slot,
        });
        let frame = rect(0.0, 0.0, WIDTH, HEIGHT);
        // SAFETY: `initWithFrame:` 是 NSView 的指定初始化方法，参数是一个 NSRect。
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };
        let options = NSTrackingAreaOptions::MouseEnteredAndExited
            | NSTrackingAreaOptions::MouseMoved
            | NSTrackingAreaOptions::ActiveInKeyWindow;
        let owner: &AnyObject = &this;
        // SAFETY: 所有者是这个视图自己，它实现了鼠标移动和离开的方法；跟踪区域由视图留着。
        let area = unsafe {
            NSTrackingArea::initWithRect_options_owner_userInfo(
                <NSTrackingArea as AnyThread>::alloc(),
                frame,
                options,
                Some(owner),
                None,
            )
        };
        this.addTrackingArea(&area);
        this
    }

    fn send(&self, pick: Pick) {
        let act = self.ivars().slot.borrow().clone();
        if let Some(act) = act {
            act(pick);
        }
    }

    /// 鼠标到了哪：在走势图的某根柱子上就把它点亮。
    fn point(&self, at: Option<NSPoint>) {
        let hover = {
            let model = self.ivars().model.borrow();
            at.filter(|_| model.tab == Tab::Overview)
                .and_then(|at| bar_at(model.report.bars.len(), at))
        };
        self.change(|model| model.hover = hover);
    }

    /// 改一改内容。真变了才重画、才重新报给辅助功能。
    fn change(&self, edit: impl FnOnce(&mut Model)) {
        let mut next = self.ivars().model.borrow().clone();
        edit(&mut next);
        if *self.ivars().model.borrow() == next {
            return;
        }
        let said_before = spoken(&self.ivars().model.borrow());
        let said = spoken(&next);
        *self.ivars().model.borrow_mut() = next;
        if said != said_before {
            super::ax::describe(self, &said, true);
        }
        self.setNeedsDisplay(true);
    }
}

// ───────────────────────── 窗口，和读文件的那个线程 ─────────────────────────

/// 谁问的：答的时候原样带回去，好知道给谁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    /// 统计窗口。
    Figures,
    /// 管理窗口的首页。
    Home,
}

/// 问一次：要哪一档、只看哪一家；各个 profile 的数据目录（照顺序）；现在几点、在哪个时区。
pub struct Ask {
    pub who: Who,
    pub period: Period,
    pub only: Option<Owner>,
    pub folders: Vec<PathBuf>,
    /// 这台机器上别的 Claude 数据目录：同一个账号在那边开的会话也算给 profile。
    pub others: Vec<PathBuf>,
    pub now_s: u64,
    pub zone_s: i64,
}

pub struct Answer {
    pub who: Who,
    pub period: Period,
    pub only: Option<Owner>,
    pub range: Range,
    pub report: Report,
    /// 这一段里一共有哪几家（不管只看哪一家，这里都是全的）。
    pub everyone: Vec<Owner>,
    pub left: u64,
}

/// 会话记录在哪。Claude Code 认 `CLAUDE_CONFIG_DIR`，没设就是家目录下的 `.claude`。
fn transcripts_root() -> Option<PathBuf> {
    let base = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".claude"),
    };
    Some(base.join("projects"))
}

/// 这台机器上不归我们管的 Claude 数据目录：没用 profile 开的那个（`Claude`），和别的启动器照
/// `Claude-<名字>` 起的那些。只读里面的会话清单，用来认出同一个账号。
fn other_data_dirs() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let support = PathBuf::from(home).join("Library/Application Support");
    let Ok(entries) = std::fs::read_dir(&support) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "Claude" || name.starts_with("Claude-"))
        })
        .filter(|path| path.join("claude-code-sessions").is_dir())
        .collect();
    found.sort();
    found
}

/// 读文件、记账、汇总，都在这个线程上。问一次答一次；头一回文件多，读一截答一次。
fn work(root: PathBuf, book: PathBuf, asks: Receiver<Ask>, answers: Sender<Answer>) {
    let mut index = Index::load(&book);
    // 两个窗口各问各的：每家只留最新的一问。
    let mut waiting: Vec<Ask> = Vec::new();
    let keep = |waiting: &mut Vec<Ask>, ask: Ask| {
        waiting.retain(|known| known.who != ask.who);
        waiting.push(ask);
    };
    while let Ok(first) = asks.recv() {
        keep(&mut waiting, first);
        let mut dirty = false;
        loop {
            while let Ok(newer) = asks.try_recv() {
                keep(&mut waiting, newer);
            }
            let scan = index.scan(&root, CHUNK);
            dirty |= scan.changed;
            for ask in &waiting {
                let binding = stats::bind(&ask.folders, &ask.others);
                let range = stats::range(ask.period, ask.now_s, ask.zone_s, index.span());
                let whole = index.report(range, &binding, None);
                let everyone = whole.owners.iter().map(|(owner, _)| *owner).collect();
                let answer = Answer {
                    who: ask.who,
                    period: ask.period,
                    only: ask.only,
                    range,
                    report: match ask.only {
                        Some(_) => index.report(range, &binding, ask.only),
                        None => whole,
                    },
                    everyone,
                    left: scan.left,
                };
                if answers.send(answer).is_err() {
                    return;
                }
            }
            if scan.left == 0 {
                break;
            }
        }
        waiting.clear();
        if dirty {
            // 存不了也不要紧：下次从头再读一遍。
            let _ = index.save(&book);
        }
    }
}

/// 和读文件的那个线程说话的两头。管理窗口留着它，首页和统计窗口都经它问。
pub struct Desk {
    asks: Sender<Ask>,
    answers: Receiver<Answer>,
    places: Places,
}

impl Desk {
    pub fn new(places: &Places) -> Self {
        let (asks, asked) = channel();
        let (answered, answers) = channel();
        if let Some(root) = transcripts_root() {
            let book = places.root.join("stats.index");
            // 线程起不来就没有数：窗口照样开，一直写着“在读”。
            let _ = std::thread::Builder::new()
                .name("stats".to_owned())
                .spawn(move || work(root, book, asked, answered));
        }
        Self {
            asks,
            answers,
            places: places.clone(),
        }
    }

    /// 现有的 profile，和它们在图上的名字、颜色。
    fn profiles(&self) -> Vec<(Profile, Face)> {
        crate::wrapper::names(&self.places)
            .into_iter()
            .filter_map(|name| {
                let profile = Profile::new(&self.places.root, &name).ok()?;
                let color = look::load(&profile).color;
                Some((profile, Face { name, color }))
            })
            .collect()
    }

    /// 问一次。那个线程不在了也不要紧：窗口照样能看上一回的数。
    pub fn ask(&self, who: Who, period: Period, only: Option<Owner>) {
        let folders = self
            .profiles()
            .iter()
            .map(|(profile, _)| profile.data_dir())
            .collect();
        let _ = self.asks.send(Ask {
            who,
            period,
            only,
            folders,
            others: other_data_dirs(),
            now_s: now_s(),
            zone_s: super::zone_secs(),
        });
    }

    /// 这一会儿答回来的，早的在前。
    pub fn answers(&self) -> Vec<Answer> {
        self.answers.try_iter().collect()
    }
}

fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// 一家在图上叫什么、什么颜色。`others` 是一共有几个不在 profile 里的账号。
fn face_of(owner: Owner, profiles: &[Face], others: usize) -> Face {
    match owner {
        Owner::Profile(index) => profiles.get(index).cloned().unwrap_or(Face {
            name: "Profile".to_owned(),
            color: OTHERS[0],
        }),
        Owner::Account(number) => Face {
            name: if others > 1 {
                format!("Other account {number}")
            } else {
                "Other account".to_owned()
            },
            color: OTHERS[(number.max(1) - 1) % OTHERS.len()],
        },
        Owner::Unknown => Face {
            name: "Unattributed".to_owned(),
            color: UNKNOWN,
        },
    }
}

/// 一串“谁”各自的名字和颜色。
fn faces(owners: &[Owner], everyone: &[Owner], profiles: &[Face]) -> Vec<Face> {
    let others = everyone
        .iter()
        .filter(|owner| matches!(owner, Owner::Account(_)))
        .count();
    owners
        .iter()
        .map(|owner| face_of(*owner, profiles, others))
        .collect()
}

/// 统计窗口。
pub struct Figures {
    window: Retained<NSWindow>,
    sheet: Retained<Sheet>,
    desk: Rc<Desk>,
    /// 上一次问是什么时候。
    asked: Cell<Option<Instant>>,
    ticking: Cell<bool>,
}

fn new_window(mtm: MainThreadMarker, sheet: &Sheet) -> Retained<NSWindow> {
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::FullSizeContentView;
    // SAFETY: 在主线程上（有 `mtm`），参数都是普通的值。
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            rect(0.0, 0.0, WIDTH, HEIGHT),
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    // SAFETY: 窗口由调用的人留着，不要它被关掉时自己释放。
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("Statistics"));
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    window.setTitlebarAppearsTransparent(true);
    window.setAcceptsMouseMovedEvents(true);
    window.setContentView(Some(sheet));
    window.setInitialFirstResponder(Some(sheet));
    window.center();
    window
}

impl Figures {
    pub fn new(mtm: MainThreadMarker, desk: Rc<Desk>) -> Rc<Self> {
        let slot: Slot = Rc::new(RefCell::new(None));
        let sheet = Sheet::new(mtm, slot.clone());
        let window = new_window(mtm, &sheet);
        let figures = Rc::new(Self {
            window,
            sheet,
            desk,
            asked: Cell::new(None),
            ticking: Cell::new(false),
        });
        let me = Rc::downgrade(&figures);
        *slot.borrow_mut() = Some(Rc::new(move |pick| {
            if let Some(me) = me.upgrade() {
                me.picked(pick);
            }
        }));
        figures
    }

    /// 拿到前面来；没开着就打开。
    pub fn show(self: &Rc<Self>) {
        self.window.makeKeyAndOrderFront(None);
        self.ask();
        if !self.ticking.replace(true) {
            self.tick();
        }
    }

    pub fn visible(&self) -> bool {
        self.window.isVisible()
    }

    fn ask(&self) {
        self.asked.set(Some(Instant::now()));
        let (period, only) = {
            let model = self.sheet.ivars().model.borrow();
            (model.period, model.only)
        };
        self.desk.ask(Who::Figures, period, only);
    }

    fn picked(&self, pick: Pick) {
        let before = {
            let model = self.sheet.ivars().model.borrow();
            (model.period, model.only)
        };
        self.sheet.change(|model| match pick {
            Pick::Tab(tab) => {
                model.tab = tab;
                model.hover = None;
            }
            Pick::Period(period) => {
                model.period = period;
                model.hover = None;
            }
            Pick::Metric(metric) => model.metric = metric,
            Pick::Only(only) => {
                model.only = only;
                model.hover = None;
            }
        });
        let after = {
            let model = self.sheet.ivars().model.borrow();
            (model.period, model.only)
        };
        if after != before {
            self.ask();
        }
    }

    /// 那个线程答回来了。问的时候选的和现在选的不一样了（人又点了别的）就不要。
    pub fn accept(&self, answer: Answer) {
        {
            let model = self.sheet.ivars().model.borrow();
            if (answer.period, answer.only) != (model.period, model.only) {
                return;
            }
        }
        let profiles = self.desk.profiles();
        let known: Vec<Face> = profiles.iter().map(|(_, face)| face.clone()).collect();
        let (from_ms, to_ms) = (answer.range.from_s * 1000, answer.range.to_s * 1000);
        let trails = profiles
            .into_iter()
            .enumerate()
            // 只看一个 profile 的时候，额度也只画它的。
            .filter(|(index, _)| match answer.only {
                Some(Owner::Profile(only)) => only == *index,
                Some(_) => false,
                None => true,
            })
            .map(|(_, (profile, face))| Trail {
                face,
                levels: stats::levels(&limits_path(&profile), from_ms, to_ms),
            })
            .filter(|trail| !trail.levels.is_empty())
            .collect();
        let owners: Vec<Owner> = answer.report.owners.iter().map(|(owner, _)| *owner).collect();
        self.sheet.change(|model| {
            model.ready = true;
            model.faces = faces(&owners, &answer.everyone, &known);
            model.everyone = answer
                .everyone
                .iter()
                .copied()
                .zip(faces(&answer.everyone, &answer.everyone, &known))
                .collect();
            model.report = answer.report;
            model.range = Some(answer.range);
            model.left = answer.left;
            model.trails = trails;
        });
    }

    fn tick(self: &Rc<Self>) {
        if !self.visible() {
            self.ticking.set(false);
            return;
        }
        if self.asked.get().is_none_or(|at| at.elapsed().as_secs() >= REFRESH_SECS) {
            self.ask();
        }
        let me = self.clone();
        let _ = super::after(TICK_SECS, move || me.tick());
    }
}

/// 一个 profile 的额度记在哪个文件里。
pub fn limits_path(profile: &Profile) -> PathBuf {
    profile.dir().join("limits")
}

// ───────────────────────── 探测 ─────────────────────────

/// 做样子的数：两个 profile、一个别的账号，三十天。
fn sample(tab: Tab) -> Model {
    let zone_s = 8 * 3600;
    let to_s = 1_796_572_800u64;
    let range = Range {
        from_s: to_s - 30 * 86_400,
        to_s,
        zone_s,
        bar_s: 86_400,
    };
    // 一串看着不规则、每次都一样的数。
    let noise = |seed: u64| (seed.wrapping_mul(2_654_435_761) >> 7) % 100;
    let sum = |output: u64, prompts: u64| Sum {
        tokens: stats::Tokens {
            input: output / 260,
            output,
            cache_write: output * 5,
            cache_read: output * 210,
        },
        replies: prompts * 24,
        prompts,
        minutes: prompts * 7,
        sessions: 1 + prompts / 30,
    };
    let add = |a: Sum, b: Sum| Sum {
        tokens: stats::Tokens {
            input: a.tokens.input + b.tokens.input,
            output: a.tokens.output + b.tokens.output,
            cache_write: a.tokens.cache_write + b.tokens.cache_write,
            cache_read: a.tokens.cache_read + b.tokens.cache_read,
        },
        replies: a.replies + b.replies,
        prompts: a.prompts + b.prompts,
        minutes: a.minutes + b.minutes,
        sessions: a.sessions + b.sessions,
    };
    let mut report = Report::default();
    let mut totals = [Sum::default(); 3];
    for day in 0..30u64 {
        let local_s = (range.from_s + day * 86_400) as i64 + zone_s;
        let weekend = stats::weekday(local_s) >= 5;
        let scale = if weekend { 12 } else { 100 };
        let by_owner: Vec<Sum> = (0..3u64)
            .map(|owner| {
                let weight = [9_000, 5_200, 2_100][owner as usize];
                let level = noise(day * 3 + owner) * scale / 100;
                sum(level * weight, level * [3, 2, 1][owner as usize] / 2)
            })
            .collect();
        for (total, part) in totals.iter_mut().zip(&by_owner) {
            *total = add(*total, *part);
        }
        report.bars.push(stats::Bar {
            local_s,
            active: by_owner.iter().map(|sum| sum.minutes).sum::<u64>() * 2 / 3,
            by_owner,
        });
    }
    report.owners = vec![
        (Owner::Profile(0), totals[0]),
        (Owner::Profile(1), totals[1]),
        (Owner::Account(1), totals[2]),
    ];
    report.total = totals.iter().fold(Sum::default(), |all, part| add(all, *part));
    report.total.sessions = 109;
    report.active = report.bars.iter().map(|bar| bar.active).sum();
    report.parallel = report.active * 27 / 100;
    report.peak = 5;
    report.depth = [
        report.active - report.parallel,
        report.parallel * 6 / 10,
        report.parallel * 3 / 10,
        report.parallel / 10,
    ];
    for (day, hours) in report.heat.iter_mut().enumerate() {
        for (hour, cell) in hours.iter_mut().enumerate() {
            let busy = (9..=22).contains(&hour) && day < 5;
            let peak = if (14..=18).contains(&hour) { 3 } else { 1 };
            let level = noise((day * 24 + hour) as u64) as u32;
            *cell = if busy {
                level * peak
            } else if level > 88 {
                level / 4
            } else {
                0
            };
        }
    }
    let share = |percent: u64| {
        let mut part = report.total;
        part.tokens.output = report.total.tokens.output * percent / 100;
        part.replies = report.total.replies * percent / 100;
        part.minutes = report.total.minutes * percent / 100;
        part.prompts = report.total.prompts * percent / 100;
        part.sessions = (109 * percent / 100).max(1);
        part
    };
    report.models = [
        ("claude-opus-5-5", 46),
        ("claude-fable-5-2", 27),
        ("claude-sonnet-5-5", 16),
        ("claude-fable-5-1", 10),
        ("claude-haiku-5-5", 1),
    ]
    .into_iter()
    .map(|(name, percent)| (name.to_owned(), share(percent)))
    .collect();
    let names = [
        ("ledger-service", "feature/batch-export", 31),
        ("claude-profiles", "claude/usage-statistics", 22),
        ("web-console", "fix/table-overflow", 14),
        ("design-tokens", "main", 9),
        ("infra-scripts", "chore/rotate-keys", 7),
        ("docs-site", "main", 6),
        ("mobile-app", "feature/offline-cache", 4),
        ("data-pipeline", "fix/late-events", 3),
        ("playground", "", 2),
        ("dotfiles", "main", 1),
        ("notes", "", 1),
    ];
    report.projects = names
        .iter()
        .map(|(name, _, percent)| stats::Project {
            name: (*name).to_owned(),
            path: format!("/Users/me/code/{name}"),
            sum: share(*percent),
        })
        .collect();
    report.sessions = (0..16u64)
        .map(|index| {
            let (name, branch, _) = names[(index as usize * 3) % names.len()];
            let last_s = to_s - 9_000 - index * 17_300 - noise(index) * 60;
            stats::SessionSum {
                project: name.to_owned(),
                branch: branch.to_owned(),
                owner: (index % 4).min(2) as usize,
                first_s: last_s - 7_200,
                last_s,
                sum: sum(40_000 + noise(index + 40) * 9_000, 4 + noise(index + 7)),
            }
        })
        .collect();
    let profiles = [
        Face {
            name: "work".to_owned(),
            color: look::PALETTE[1].1,
        },
        Face {
            name: "personal".to_owned(),
            color: look::PALETTE[0].1,
        },
    ];
    // 额度：每周的慢慢涨、七天一清；五小时的一天里涨涨落落。
    let trail = |face: &Face, pace: u64| Trail {
        face: face.clone(),
        levels: (0..30 * 8u64)
            .map(|step| {
                let at_s = range.from_s + step * 10_800;
                let week = ((step * pace / 8) % 100) as u8;
                let five = ((noise(step + pace) * (step % 8)) / 8) as u8;
                (at_s * 1000, Some(five), Some(week))
            })
            .collect(),
    };
    let sample_owners: Vec<Owner> = report.owners.iter().map(|(owner, _)| *owner).collect();
    Model {
        tab,
        period: Period::Month,
        metric: Metric::Output,
        ready: true,
        faces: faces(&sample_owners, &sample_owners, &profiles),
        only: None,
        everyone: sample_owners
            .iter()
            .copied()
            .zip(faces(&sample_owners, &sample_owners, &profiles))
            .collect(),
        trails: vec![trail(&profiles[0], 13), trail(&profiles[1], 5)],
        report,
        range: Some(range),
        left: 0,
        hover: None,
    }
}

fn tab_named(name: &str) -> Option<Tab> {
    Tab::ALL
        .into_iter()
        .find(|tab| tab.title().eq_ignore_ascii_case(name))
}

/// 不弹出来，把统计窗口的一页画成一张 PNG，里面是做样子的数。探测用。
pub fn render(mtm: MainThreadMarker, dark: bool, tab: &str, out: &Path) -> Result<(), String> {
    let tab = tab_named(tab).ok_or("no such page: overview, activity or projects")?;
    let sheet = Sheet::new(mtm, Rc::new(RefCell::new(None)));
    let window = new_window(mtm, &sheet);
    // SAFETY: AppKit 导出的两个常量，进程存续期间一直有效。
    let name = unsafe {
        if dark {
            NSAppearanceNameDarkAqua
        } else {
            NSAppearanceNameAqua
        }
    };
    let appearance = NSAppearance::appearanceNamed(name).ok_or("no such appearance")?;
    window.setAppearance(Some(&appearance));
    sheet.change(|model| *model = sample(tab));
    super::write_png(&sheet, if dark { 0.17 } else { 0.93 }, out)
}

/// 不弹出来，列出统计窗口交给辅助功能的东西。探测用。
pub fn spoken_tree(mtm: MainThreadMarker, tab: &str) -> Vec<String> {
    let sheet = Sheet::new(mtm, Rc::new(RefCell::new(None)));
    let window = new_window(mtm, &sheet);
    sheet.change(|model| *model = sample(tab_named(tab).unwrap_or_default()));
    super::ax::tree(&window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_axis_tops_out_at_a_round_number() {
        let tops: Vec<u64> = [0, 1, 2, 3, 7, 10, 11, 49, 51, 758_804, 1_484_891]
            .into_iter()
            .map(ceiling)
            .collect();
        assert_eq!(tops, [1, 1, 2, 3, 8, 10, 15, 50, 60, 800_000, 1_500_000]);
        assert_eq!(tidy("2.00M"), "2M");
        assert_eq!(tidy("1.50M"), "1.5M");
        assert_eq!(tidy("750K"), "750K");
        assert_eq!(tidy("100 h"), "100 h");
        assert_eq!(tidy("7.5 h"), "7.5 h");
    }

    #[test]
    fn a_click_lands_on_what_is_drawn_there() {
        let middle_of = |area: NSRect| {
            NSPoint::new(
                area.origin.x + area.size.width / 2.0,
                area.origin.y + area.size.height / 2.0,
            )
        };
        assert_eq!(
            hit(Tab::Overview, &[], middle_of(tab_rect(2))),
            Some(Pick::Tab(Tab::Projects))
        );
        assert_eq!(
            hit(Tab::Projects, &[], middle_of(period_rect(0))),
            Some(Pick::Period(Period::Today))
        );
        assert_eq!(
            hit(Tab::Overview, &[], middle_of(metric_rect(3))),
            Some(Pick::Metric(Metric::Active))
        );
        // 别的页上没有“看哪个量”那组按钮。
        assert_eq!(hit(Tab::Activity, &[], middle_of(metric_rect(3))), None);
        assert_eq!(hit(Tab::Overview, &[], NSPoint::new(5.0, 5.0)), None);
        // 账号那一排：头一个是全部，后面一家一个，都靠右、不出界、不压着页签。
        let everyone = sample(Tab::Overview).everyone;
        let row = chips(&everyone);
        assert_eq!(row.len(), everyone.len() + 1);
        assert_eq!(hit(Tab::Projects, &everyone, middle_of(row[0].0)), Some(Pick::Only(None)));
        assert_eq!(
            hit(Tab::Projects, &everyone, middle_of(row[2].0)),
            Some(Pick::Only(Some(Owner::Profile(1))))
        );
        let last = row[row.len() - 1].0;
        assert!((last.origin.x + last.size.width - RIGHT).abs() < 0.01);
        let tabs_end = tab_rect(2).origin.x + tab_rect(2).size.width;
        assert!(row[0].0.origin.x > tabs_end);
        // 多到排不下：排得下几个算几个。
        let crowd: Vec<(Owner, Face)> = (1..40)
            .map(|number| (Owner::Account(number), face_of(Owner::Account(number), &[], 40)))
            .collect();
        let shown = chips(&crowd);
        assert!(shown.len() < crowd.len());
        assert!(shown[0].0.origin.x > tabs_end);
    }

    #[test]
    fn the_mouse_finds_its_bar() {
        let plot = plot_rect();
        let at = |part: f64| NSPoint::new(plot.origin.x + plot.size.width * part, plot.origin.y + 20.0);
        assert_eq!(bar_at(30, at(0.0)), Some(0));
        assert_eq!(bar_at(30, at(0.999)), Some(29));
        assert_eq!(bar_at(30, at(0.5)), Some(15));
        assert_eq!(bar_at(0, at(0.5)), None);
        assert_eq!(bar_at(30, NSPoint::new(plot.origin.x - 40.0, plot.origin.y)), None);
    }

    #[test]
    fn everything_fits_inside_the_window() {
        for index in 0..2 {
            let area = low_rect(index);
            assert!(area.origin.x + area.size.width <= RIGHT + 0.01);
            assert!(area.origin.y + area.size.height <= HEIGHT - EDGE + 0.01);
        }
        let depth = depth_rect();
        assert!((depth.origin.x + depth.size.width - RIGHT).abs() < 0.01);
        let last = metric_rect(Metric::ALL.len() - 1);
        assert!(last.origin.x + last.size.width <= RIGHT - PAD + 0.01);
        const { assert!(LOW_H >= 5.0 * 27.0 + 44.0) };
        assert_eq!(label_step(7), 1);
        assert_eq!(label_step(30), 4);
        assert_eq!(label_step(24), 3);
    }

    #[test]
    fn the_sample_pages_say_what_they_draw() {
        for tab in Tab::ALL {
            let model = sample(tab);
            let said: Vec<String> = spoken(&model).into_iter().map(|(text, _)| text).collect();
            assert!(said.iter().any(|text| text == "Statistics"));
            assert!(said.iter().any(|text| text.contains(", selected")));
            for (caption, value, _) in tiles(&model) {
                assert!(
                    said.iter().any(|text| text.starts_with(&format!("{caption}: {value}"))),
                    "{caption}"
                );
            }
        }
        let overview = sample(Tab::Overview);
        assert_eq!(overview.faces.len(), 3);
        assert_eq!(overview.faces[2].name, "Other account");
        assert_eq!(account_lines(&overview)[0].share, 1.0);
    }
}
