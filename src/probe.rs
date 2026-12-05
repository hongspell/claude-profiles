//! 探测命令：只看不改，用来查机制和取证。和窗口有关的那几个在界面程序里（`ui::inspect`）。

use std::collections::HashSet;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crate::ffi;
use crate::procs::{self, user_data_dir};

/// 认不出的子命令返回 `None`，由调用方打印用法。
pub fn run(words: &[&str]) -> Option<ExitCode> {
    Some(match words {
        ["watch-forks", secs, rest @ ..] => watch_forks(secs.parse().ok()?, rest.first().copied()),
        ["args", pid] => show_args(pid.parse().ok()?),
        ["files", pid] => show_files(pid.parse().ok()?),
        ["singleton", dir] => singleton(Path::new(dir)),
        ["claudes"] => claudes(),
        _ => return None,
    })
}

/// 盯 launchd（pid 1）的 fork 事件。fork 的那一刻子进程还是 launchd 的映像，
/// 所以对每个新 pid 再跟踪 exec，每次 exec 后才看路径和参数。
fn watch_forks(secs: u64, filter: Option<&str>) -> ExitCode {
    let watch = match ffi::ProcWatch::new(1) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("Can't watch launchd's forks: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut known: HashSet<i32> = ffi::all_pids().into_iter().collect();
    let deadline = Instant::now() + Duration::from_secs(secs);
    let (mut forks, mut execs, mut shown) = (0u32, 0u32, 0u32);
    println!(
        "Watching pid 1 for {secs} seconds; {} processes already exist",
        known.len()
    );
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let event = match watch.wait(left.as_millis().min(1000) as u64) {
            Ok(Some(ev)) => ev,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("kevent failed: {e}");
                return ExitCode::FAILURE;
            }
        };
        match event {
            ffi::ProcEvent::Fork => {
                forks += 1;
                let current: HashSet<i32> = ffi::all_pids().into_iter().collect();
                for &pid in current.difference(&known) {
                    // 已经退出的会注册失败，忽略。注册前就 exec 完的，这里补看一次。
                    if watch.track(pid).is_ok() && report(pid, "fork", filter) {
                        shown += 1;
                    }
                }
                known = current;
            }
            ffi::ProcEvent::Exec(pid) => {
                execs += 1;
                if report(pid, "exec", filter) {
                    shown += 1;
                }
            }
            ffi::ProcEvent::Exit(pid) => {
                known.remove(&pid);
            }
        }
    }
    println!("Done: {forks} fork events, {execs} exec events, {shown} reports matching the filter");
    ExitCode::SUCCESS
}

/// 打印一个进程此刻的路径和参数；路径不符合过滤条件时不打印，返回 false。
fn report(pid: i32, when: &str, filter: Option<&str>) -> bool {
    let seen_at = procs::now_micros();
    let Some(path) = ffi::pid_path(pid) else {
        return false;
    };
    let path = path.to_string_lossy().into_owned();
    if filter.is_some_and(|f| !path.contains(f)) {
        return false;
    }
    let lag_ms = ffi::pid_start_micros(pid)
        .map(|s| (seen_at.saturating_sub(s) / 1000).to_string())
        .unwrap_or_else(|| "?".into());
    let args = ffi::pid_args(pid);
    let profile = args.as_deref().and_then(user_data_dir);
    println!(
        "[{when}] pid {pid}, {lag_ms} ms after start\n  path {path}\n  argument count {:?}\n  data folder {profile:?}\n  parent and process group {:?}",
        args.as_ref().map(Vec::len),
        ffi::pid_parent_and_group(pid)
    );
    true
}

fn show_args(pid: i32) -> ExitCode {
    println!("path {:?}", ffi::pid_path(pid));
    match ffi::pid_args(pid) {
        Some(args) => {
            println!("data folder {:?}", user_data_dir(&args));
            for (i, a) in args.iter().enumerate() {
                println!("  [{i}] {a}");
            }
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("Can't read the arguments of pid {pid}");
            ExitCode::FAILURE
        }
    }
}

/// 一个进程此刻打开着的文件和目录。代替 `lsof`（它会卡几十秒）。
fn show_files(pid: i32) -> ExitCode {
    match ffi::open_file_paths(pid) {
        Some(mut paths) => {
            paths.sort();
            paths.dedup();
            for path in &paths {
                println!("{}", path.display());
            }
            ExitCode::SUCCESS
        }
        None => {
            eprintln!("Can't read the open files of pid {pid}");
            ExitCode::FAILURE
        }
    }
}

/// Chromium 在数据目录里放一个符号链接 `SingletonLock -> <主机名>-<pid>`。
/// 它指向的进程活着、并且命令行带着同一个数据目录，就说明参数确实生效了。
fn singleton(dir: &Path) -> ExitCode {
    let link = dir.join("SingletonLock");
    let target = match std::fs::read_link(&link) {
        Ok(t) => t.to_string_lossy().into_owned(),
        Err(e) => {
            println!("No lock ({e}): no instance is using this data folder right now");
            return ExitCode::from(1);
        }
    };
    let Some(pid) = target
        .rsplit('-')
        .next()
        .and_then(|p| p.parse::<i32>().ok())
    else {
        println!("Can't make sense of the lock: {target}");
        return ExitCode::FAILURE;
    };
    let alive = ffi::pid_alive(pid);
    let args = ffi::pid_args(pid);
    let same_dir = args
        .as_deref()
        .and_then(user_data_dir)
        .is_some_and(|d| Path::new(d) == dir);
    println!(
        "lock -> {target}\n  pid {pid} alive: {alive}\n  path {:?}\n  same data folder on its command line: {same_dir}",
        ffi::pid_path(pid)
    );
    if alive && same_dir {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// 列出所有 Claude 主进程和它们用的数据目录。
fn claudes() -> ExitCode {
    for claude in procs::claude_mains() {
        let dir = claude.data_dir.as_deref().unwrap_or("(default)");
        println!(
            "pid {}  data folder {dir}\n  {}",
            claude.pid,
            claude.path.display()
        );
    }
    ExitCode::SUCCESS
}
