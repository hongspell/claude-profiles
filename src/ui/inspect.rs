//! 和窗口有关的探测命令：只看不改，用来查机制、给测试取证。经 `claude-profiles probe …` 转过来。

use std::process::ExitCode;
use std::time::{Duration, Instant};

use std::path::Path;

use super::{chooser, demo, links, overlay, status, windows};
use crate::look::{Color, Look};

/// 认不出的子命令返回 `None`，由调用方打印用法。
pub fn run(words: &[&str]) -> Option<ExitCode> {
    Some(match words {
        ["session"] => session(),
        ["identity"] => identity(),
        ["windows"] => windows(None),
        ["windows", "front"] => front(),
        ["windows", pid] => windows(Some(pid.parse().ok()?)),
        ["watch-windows", secs, pids @ ..] => {
            let pids: Option<Vec<i32>> = pids.iter().map(|pid| pid.parse().ok()).collect();
            watch_windows(secs.parse().ok()?, &pids?)
        }
        ["test-window", secs, rest @ ..] => demo::run(secs.parse().ok()?, rest),
        ["overlay", pid, secs, rest @ ..] => overlay(pid.parse().ok()?, secs.parse().ok()?, rest),
        ["handler", scheme] => handler(scheme),
        ["set-handler", scheme, app] => set_handler(scheme, app),
        ["url-sink", secs] => url_sink(secs.parse().ok()?),
        ["render", "chooser", count, look, out] => {
            render_chooser(count.parse().ok()?, look, Path::new(out))
        }
        ["render", "badges", out] => render_badges(Path::new(out), None),
        ["render", "badges", out, copy] => render_badges(Path::new(out), Some(Path::new(copy))),
        ["render", "motion", look, out] => {
            use objc2_app_kit::NSApplicationActivationPolicy;
            let (mtm, _app) = super::start(NSApplicationActivationPolicy::Accessory)?;
            let done = super::glow::motion_sheet(mtm, *look == "dark", Path::new(out));
            report(done, Path::new(out))
        }
        ["render", "manager", look, out] => render_manager(look, Path::new(out)),
        ["render", "stats", page, look, out] => {
            use objc2_app_kit::NSApplicationActivationPolicy;
            let (mtm, _app) = super::start(NSApplicationActivationPolicy::Accessory)?;
            let done = super::figures::render(mtm, *look == "dark", page, Path::new(out));
            report(done, Path::new(out))
        }
        // 读一个数据目录里的用量，照管理窗口会显示的样子说出来。只读。
        ["usage", folder] => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| {
                    u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
                });
            match crate::usage::read(Path::new(folder), now) {
                Some(usage) => println!("{usage:?}\nas of {}", crate::usage::ago(now, usage.at_ms)),
                None => println!("No usage recorded there"),
            }
            ExitCode::SUCCESS
        }
        // 把一棵目录树里的会话记录记成一本账（存在给的那个文件里），说出用了多久、最近七天的合计。只读记录。
        ["stats", root, index] => {
            let started = std::time::Instant::now();
            let mut book = crate::stats::Index::load(Path::new(index));
            let loaded = started.elapsed();
            let mut read = 0;
            loop {
                let scan = book.scan(Path::new(root), 1 << 30);
                read += scan.read;
                println!("read {} MiB, {} MiB left", read >> 20, scan.left >> 20);
                if scan.left == 0 {
                    break;
                }
            }
            let scanned = started.elapsed();
            if let Err(e) = book.save(Path::new(index)) {
                println!("can't save the index: {e}");
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            let range = crate::stats::Range {
                from_s: now.saturating_sub(30 * 86_400),
                to_s: now,
                zone_s: super::zone_secs(),
                bar_s: 86_400,
            };
            let report = book.report(range, &crate::stats::Binding::default(), None);
            println!(
                "load {loaded:?}, scan {:?}, save+report {:?}",
                scanned - loaded,
                started.elapsed() - scanned
            );
            println!("span {:?}", book.span());
            println!(
                "7 days: {:?}\nactive {} parallel {} peak {}",
                report.total, report.active, report.parallel, report.peak
            );
            for (owner, sum) in &report.owners {
                println!("{owner:?}: out {} prompts {}", sum.tokens.output, sum.prompts);
            }
            for (model, sum) in &report.models {
                println!("{model}: out {} replies {}", sum.tokens.output, sum.replies);
            }
            for bar in &report.bars {
                println!(
                    "bar {}: out {} active {}",
                    crate::ffi::local_time_at(bar.local_s - range.zone_s),
                    bar.by_owner.iter().map(|sum| sum.tokens.output).sum::<u64>(),
                    bar.active
                );
            }
            println!("projects {} sessions {}", report.projects.len(), report.sessions.len());
            ExitCode::SUCCESS
        }
        ["render", "tagged", original, color, out] => {
            use objc2_app_kit::NSApplicationActivationPolicy;
            let _started = super::start(NSApplicationActivationPolicy::Accessory)?;
            let done = Color::parse(color)
                .ok_or_else(|| format!("{color} is not a color"))
                .and_then(|color| super::icon::tagged_png(Path::new(original), color))
                .and_then(|png| {
                    std::fs::write(out, png).map_err(|e| format!("can't write it: {e}"))
                });
            report(done, Path::new(out))
        }
        ["render", "icon", out] => {
            use objc2_app_kit::NSApplicationActivationPolicy;
            let _started = super::start(NSApplicationActivationPolicy::Accessory)?;
            let out = Path::new(out);
            let bytes = if out.extension().is_some_and(|kind| kind == "png") {
                super::icon::png(1024)
            } else {
                super::icon::icns()
            };
            let done = bytes.and_then(|bytes| {
                std::fs::write(out, bytes).map_err(|e| format!("Can't write it: {e}"))
            });
            report(done, out)
        }
        ["render", "menu", look, out] => {
            use objc2_app_kit::NSApplicationActivationPolicy;
            let (mtm, _app) = super::start(NSApplicationActivationPolicy::Accessory)?;
            let done = status::render_panel(mtm, *look == "dark", Path::new(out));
            report(done, Path::new(out))
        }
        ["spoken", what] => {
            use objc2_app_kit::NSApplicationActivationPolicy;
            let (mtm, _app) = super::start(NSApplicationActivationPolicy::Accessory)?;
            let lines = match *what {
                "manager" | "manager-empty" | "manager-many" => {
                    super::manager::spoken_tree(mtm, sample_count(what))
                }
                "menu" => status::spoken_tree(mtm),
                "stats-overview" | "stats-activity" | "stats-projects" => {
                    super::figures::spoken_tree(mtm, what.trim_start_matches("stats-"))
                }
                _ => return None,
            };
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        _ => return None,
    })
}

/// 把选择框画成一张 PNG（不弹出来）。`count` 是去处的个数，`look` 是 `light` 或 `dark`。
fn render_chooser(count: usize, look: &str, out: &Path) -> ExitCode {
    use objc2_app_kit::NSApplicationActivationPolicy;
    let dark = match look {
        "dark" => true,
        "light" => false,
        _ => {
            eprintln!("The appearance must be light or dark");
            return ExitCode::from(2);
        }
    };
    let Some((mtm, _app)) = super::start(NSApplicationActivationPolicy::Accessory) else {
        return ExitCode::FAILURE;
    };
    let names = [
        "work",
        "personal",
        "side project",
        "client",
        "test",
        "spare",
    ];
    let options: Vec<String> = names
        .iter()
        .take(count.max(1))
        .map(|n| (*n).to_owned())
        .collect();
    let question = chooser::Question {
        title: "Open this link with which Claude?",
        detail: "claude://login/callback?…",
        options: &options,
        default: 1,
        icon_of: Some(Path::new("/Applications/Claude.app")),
    };
    let done = chooser::render(mtm, &question, dark, out);
    report(done, out)
}

/// 把管理窗口画成一张 PNG。`look` 是 light、dark，或者后面加 `-empty` 看一个 profile 都没有时的样子。
fn render_manager(look: &str, out: &Path) -> ExitCode {
    use objc2_app_kit::NSApplicationActivationPolicy;
    let Some((mtm, _app)) = super::start(NSApplicationActivationPolicy::Accessory) else {
        return ExitCode::FAILURE;
    };
    let dark = look.starts_with("dark");
    report(
        super::manager::render(mtm, dark, sample_count(look), look.contains("-open"), look.contains("-quiet"), out),
        out,
    )
}

/// 管理窗口的探测里放几个做样子的 profile：名字以 `-empty` 结尾是一个都没有，`-many` 是多到要滚，否则四个。
fn sample_count(what: &str) -> usize {
    if what.ends_with("-empty") {
        0
    } else if what.ends_with("-many") {
        14
    } else {
        4
    }
}

/// 把调色板里每种颜色的菜单栏徽标画成一张 TIFF：深浅两种菜单栏底色，各带一个有红点的。
fn render_badges(out: &Path, copy: Option<&Path>) -> ExitCode {
    use objc2_app_kit::NSApplicationActivationPolicy;
    let Some(_started) = super::start(NSApplicationActivationPolicy::Accessory) else {
        return ExitCode::FAILURE;
    };
    let letters = ["W", "P", "S", "试", "2", "客", "A", ""];
    let samples: Vec<(String, Color)> = crate::look::PALETTE
        .iter()
        .zip(letters)
        .map(|((_, color), letter)| (letter.to_owned(), *color))
        .collect();
    let done = status::sample_sheet(&samples, 4.0, copy)
        .ok_or_else(|| "can't render it".to_owned())
        .and_then(|data| {
            std::fs::write(out, data.to_vec()).map_err(|e| format!("can't write it: {e}"))
        });
    report(done, out)
}

fn report(done: Result<(), String>, out: &Path) -> ExitCode {
    match done {
        Ok(()) => {
            println!("Wrote {}", out.display());
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("Rendering failed: {why}");
            ExitCode::FAILURE
        }
    }
}

/// 系统现在把某个协议交给谁，还有谁声明了能处理它。只读。
fn handler(scheme: &str) -> ExitCode {
    match links::handler_of(scheme) {
        Some(app) => println!("handler {}", app.display()),
        None => println!("handler -"),
    }
    for app in links::candidates_for(scheme) {
        println!("candidate {}", app.display());
    }
    ExitCode::SUCCESS
}

/// 改系统的设置：以后把某个协议交给这个应用。只该拿测试用的协议名来试。
fn set_handler(scheme: &str, app: &str) -> ExitCode {
    match links::set_handler(std::path::Path::new(app), scheme, Duration::from_secs(5)) {
        Ok(()) => {
            println!("ok");
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("The change failed: {why}");
            ExitCode::FAILURE
        }
    }
}

/// 起一个什么都不显示的应用，把系统递来的链接一行一个打印出来，到时限退出。
fn url_sink(secs: u64) -> ExitCode {
    use objc2_app_kit::NSApplicationActivationPolicy;
    let Some((mtm, app)) = super::start(NSApplicationActivationPolicy::Accessory) else {
        return ExitCode::FAILURE;
    };
    println!("pid {}", std::process::id());
    let _inbox = links::listen(mtm, &app, |urls| {
        for url in urls {
            println!("url {url}");
        }
    });
    let _ = super::after(secs as f64, || std::process::exit(0));
    app.run();
    ExitCode::SUCCESS
}

/// 窗口服务器眼里的窗口：某个进程的全部窗口（别的空间里的、最小化的也算），或者不给 pid 时每个进程各有几个。
/// 每个窗口一行，字段之间用空格隔开，测试脚本直接按这个格式读。
fn windows(pid: Option<i32>) -> ExitCode {
    let Some(all) = windows::all() else {
        eprintln!("Can't get the window list (no graphical session?)");
        return ExitCode::FAILURE;
    };
    // 屏幕上那些窗口从前到后的次序：数字越小越靠前。
    let order: Vec<u32> = windows::on_screen()
        .unwrap_or_default()
        .iter()
        .map(|window| window.id)
        .collect();
    match pid {
        Some(pid) => {
            let mine: Vec<_> = all.iter().filter(|window| window.pid == pid).collect();
            for window in &mine {
                let depth = order
                    .iter()
                    .position(|&id| id == window.id)
                    .map_or_else(|| "-".to_owned(), |depth| depth.to_string());
                println!(
                    "window id={} layer={} x={} y={} w={} h={} alpha={} onscreen={} depth={depth}",
                    window.id,
                    window.layer,
                    window.bounds.x,
                    window.bounds.y,
                    window.bounds.w,
                    window.bounds.h,
                    window.alpha,
                    u8::from(window.on_screen),
                );
            }
            println!(
                "pid {pid}: {} windows, {} of them on screen; {} system-wide",
                mine.len(),
                mine.iter().filter(|window| window.on_screen).count(),
                all.len()
            );
        }
        None => {
            let mut owners: Vec<(i32, &str, usize, usize)> = Vec::new();
            for window in &all {
                match owners.iter_mut().find(|owner| owner.0 == window.pid) {
                    Some(owner) => {
                        owner.2 += 1;
                        owner.3 += usize::from(window.on_screen);
                    }
                    None => {
                        owners.push((window.pid, &window.owner, 1, usize::from(window.on_screen)))
                    }
                }
            }
            owners.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
            for (pid, owner, total, shown) in &owners {
                println!("pid {pid} {owner}: {total} windows, {shown} of them on screen");
            }
            println!(
                "{} windows system-wide, {} on screen",
                all.len(),
                order.len()
            );
        }
    }
    ExitCode::SUCCESS
}

fn describe(window: &windows::WindowInfo) -> String {
    format!(
        "id={} pid={} owner={:?} layer={} x={} y={} w={} h={} alpha={}",
        window.id,
        window.pid,
        window.owner,
        window.layer,
        window.bounds.x,
        window.bounds.y,
        window.bounds.w,
        window.bounds.h,
        window.alpha
    )
}

/// 此刻屏幕上的窗口，从最前面到最后面，每个一行。
fn front() -> ExitCode {
    let Some(shown) = windows::on_screen() else {
        eprintln!("Can't get the window list (no graphical session?)");
        return ExitCode::FAILURE;
    };
    for (depth, window) in shown.iter().enumerate() {
        println!("depth={depth} {}", describe(window));
    }
    println!("{} windows on screen", shown.len());
    ExitCode::SUCCESS
}

/// 盯着屏幕上的窗口看一阵：有变化（多了、少了、动了、次序变了）就打印一次。
/// 给了 pid 就只看这些进程的窗口，外加 Dock 的（调度中心是它画的）；不给就全看。
fn watch_windows(secs: u64, pids: &[i32]) -> ExitCode {
    let started = Instant::now();
    let mut before: Vec<String> = Vec::new();
    let mut samples = 0u32;
    let mut spent = Duration::ZERO;
    while started.elapsed() < Duration::from_secs(secs) {
        let asked = Instant::now();
        let Some(shown) = windows::on_screen() else {
            eprintln!("Can't get the window list (no graphical session?)");
            return ExitCode::FAILURE;
        };
        spent += asked.elapsed();
        samples += 1;
        let now: Vec<String> = shown
            .iter()
            .enumerate()
            .filter(|(_, window)| {
                pids.is_empty() || pids.contains(&window.pid) || window.owner == "Dock"
            })
            .map(|(depth, window)| format!("depth={depth} {}", describe(window)))
            .collect();
        if now != before {
            println!(
                "--- {} ms: {} windows on screen",
                started.elapsed().as_millis(),
                shown.len()
            );
            for line in &now {
                println!("{line}");
            }
            before = now;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    println!(
        "Done: took the window list {samples} times, {} µs each on average",
        spent.as_micros() / u128::from(samples.max(1))
    );
    ExitCode::SUCCESS
}

/// 给任意一个进程的窗口开叠加层（边框和名字标签），日志打在标准输出上。试验和测试用，到点自己结束。
/// 选项：`name=` `color=` `width=` `border=on|off` `label=on|off`，
/// 以及试验用的 `behavior=<数>`、测试钩子 `pause=<何时>:<多久>`、`leak=<何时>:<几个>`（毫秒）、
/// `deaf=on`（不理会锁屏和睡眠：测试可能正好在锁着屏的时候跑）。
fn overlay(pid: i32, secs: u64, options: &[&str]) -> ExitCode {
    let mut name = "probe".to_owned();
    let mut look = Look::with_color(Color::rgb(0xe8, 0x73, 0x5a));
    // 探测多半是看边框的：菜单栏项要了才放（`menu=on`）。
    look.menu = false;
    let mut behavior = None;
    let mut borders = true;
    let mut hooks = overlay::Hooks::default();
    let pair = |text: &str| -> Option<(u64, u64)> {
        let (a, b) = text.split_once(':')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    for option in options {
        let Some((key, value)) = option.split_once('=') else {
            eprintln!("Can't make sense of {option:?}: options are written key=value");
            return ExitCode::from(2);
        };
        let done = match key {
            "name" => {
                name = value.to_owned();
                Ok(())
            }
            "behavior" => {
                let digits = value.trim_start_matches("0x");
                let radix = if digits.len() == value.len() { 10 } else { 16 };
                usize::from_str_radix(digits, radix)
                    .map(|bits| behavior = Some(bits))
                    .map_err(|_| format!("behavior must be a number, not {value:?}"))
            }
            "pause" => pair(value)
                .map(|at| hooks.pause = Some(at))
                .ok_or_else(|| format!("pause is written when:how-long, not {value:?}")),
            "deaf" => match value {
                "on" => {
                    hooks.deaf = true;
                    Ok(())
                }
                "off" => Ok(()),
                _ => Err(format!("deaf must be on or off, not {value:?}")),
            },
            "allowed" => match value {
                "on" => Ok(()),
                "off" => {
                    borders = false;
                    Ok(())
                }
                _ => Err(format!("allowed must be on or off, not {value:?}")),
            },
            "leak" => pair(value)
                .map(|(at, count)| hooks.leak = Some((at, count as usize)))
                .ok_or_else(|| format!("leak is written when:how-many, not {value:?}")),
            _ => look.set(key, value),
        };
        if let Err(why) = done {
            eprintln!("{why}");
            return ExitCode::from(2);
        }
    }
    overlay::run(overlay::Config {
        pid,
        name,
        look,
        profile: None,
        places: None,
        sources: None,
        parent: None,
        hangup: false,
        lifetime: Some(secs),
        sink: overlay::Sink::Stdout,
        verbose: true,
        behavior,
        borders,
        hooks,
    })
}

/// 系统认为这个可执行文件的应用标识是什么。
fn identity() -> ExitCode {
    match super::identifier() {
        Some(id) => println!("identifier={id}"),
        None => println!("identifier=(none)"),
    }
    ExitCode::SUCCESS
}

/// 直接问系统此刻的状态：会话在不在前台、屏幕锁没锁、主屏是不是灭着。
fn session() -> ExitCode {
    match windows::session() {
        Some(state) => {
            println!(
                "on_console={} locked={} display_asleep={}",
                u8::from(state.on_console),
                u8::from(state.locked),
                u8::from(state.display_asleep)
            );
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("Can't get the session state (no graphical session?)");
            ExitCode::FAILURE
        }
    }
}
