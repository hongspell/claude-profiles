//! 在进程表里找 Claude 主进程。只读。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::ffi;

pub const USER_DATA_DIR_FLAG: &str = "--user-data-dir=";

/// 主进程的可执行文件都以这个结尾；渲染进程等辅助进程在 `Frameworks/…Helper….app` 里，不匹配。
pub const MAIN_BINARY_SUFFIX: &str = "Contents/MacOS/Claude";

/// Electron 的“重启助手”带的参数。应用自己重启时先起一个带这个参数的辅助进程，
/// 它等老的主进程退出，再把新的拉起来。
pub const RELAUNCHER_FLAG: &str = "--type=relauncher";

/// 一个 Claude 主进程。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeMain {
    pub pid: i32,
    pub path: PathBuf,
    /// 命令行里 `--user-data-dir=` 的值；没带这个参数（用默认数据目录）或读不到命令行时是 `None`。
    pub data_dir: Option<String>,
}

/// 现在的时刻（自 1970 起的微秒），和 `ffi::pid_start_micros` 同一个量纲。
pub fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

pub fn user_data_dir(args: &[String]) -> Option<&str> {
    args.iter().find_map(|a| a.strip_prefix(USER_DATA_DIR_FLAG))
}

/// 当前所有的 Claude 主进程，原版和各个副本都算。
pub fn claude_mains() -> Vec<ClaudeMain> {
    ffi::all_pids()
        .into_iter()
        .filter_map(|pid| {
            let path = ffi::pid_path(pid)?;
            if !path.ends_with(MAIN_BINARY_SUFFIX) {
                return None;
            }
            let args = ffi::pid_args(pid);
            let data_dir = args.as_deref().and_then(user_data_dir).map(str::to_owned);
            Some(ClaudeMain {
                pid,
                path,
                data_dir,
            })
        })
        .collect()
}

impl ClaudeMain {
    /// 它是不是在用这个数据目录。按路径比较而不是按字符串：末尾多一个斜杠也算同一个目录。
    pub fn uses(&self, data_dir: &Path) -> bool {
        self.data_dir
            .as_deref()
            .is_some_and(|dir| Path::new(dir) == data_dir)
    }
}

/// 这个进程是不是系统直接启动的应用主进程：父进程是 launchd，并且自己是进程组长。
///
/// 从 Dock、Finder、`open`、登录时恢复、崩溃后“重新打开”、安装器装完拉起，都经过 LaunchServices，
/// 起来的进程都是这个样子。某个应用自己起的子进程，父进程是那个应用；父进程退出后被 launchd 收养的，
/// 不是进程组长。那两种都不是“用户（或系统）启动了一个 Claude”。
pub fn launched_by_system(pid: i32) -> bool {
    ffi::pid_parent_and_group(pid).is_some_and(|(parent, group)| parent == 1 && group == pid)
}

/// 正在用这个数据目录的 Claude 主进程。Claude 自己不拦重复启动，所以要靠这个判断。
pub fn running_with_data_dir(data_dir: &Path) -> Option<i32> {
    claude_mains()
        .into_iter()
        .find(|claude| claude.uses(data_dir))
        .map(|claude| claude.pid)
}

/// 可执行文件在这个应用包里的任意一个进程（主进程、渲染进程等辅助进程都算）。
/// 有的话这个包就不能被替换或删除。
pub fn running_from(bundle: &Path) -> Option<i32> {
    ffi::all_pids()
        .into_iter()
        .find(|&pid| ffi::pid_path(pid).is_some_and(|path| path.starts_with(bundle)))
}

/// 可执行文件在这个应用包里的重启助手。有它在，就说明这个应用正在自己重启。
pub fn relauncher_in(bundle: &Path) -> Option<i32> {
    ffi::all_pids().into_iter().find(|&pid| {
        ffi::pid_path(pid).is_some_and(|path| path.starts_with(bundle))
            && ffi::pid_args(pid).is_some_and(|args| args.iter().any(|arg| arg == RELAUNCHER_FLAG))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude(data_dir: Option<&str>) -> ClaudeMain {
        ClaudeMain {
            pid: 1,
            path: PathBuf::from("/x.app/Contents/MacOS/Claude"),
            data_dir: data_dir.map(str::to_owned),
        }
    }

    #[test]
    fn flag_is_found_among_other_arguments() {
        let args = ["Claude", "--foo", "--user-data-dir=/a b/c"].map(String::from);
        assert_eq!(user_data_dir(&args), Some("/a b/c"));
        assert_eq!(user_data_dir(&args[..2]), None);
    }

    #[test]
    fn data_dir_is_matched_as_a_path() {
        let dir = Path::new("/r/profiles/x/Claude-x");
        assert!(claude(Some("/r/profiles/x/Claude-x")).uses(dir));
        assert!(claude(Some("/r/profiles/x/Claude-x/")).uses(dir));
        assert!(!claude(Some("/r/profiles/x/Claude-x-3p")).uses(dir));
        assert!(!claude(None).uses(dir));
    }

    #[test]
    fn a_process_started_by_another_program_is_not_from_the_system() {
        // 测试程序是 cargo 起的，不是 launchd 起的。launchd 自己也不算。
        assert!(!launched_by_system(std::process::id() as i32));
        assert!(!launched_by_system(1));
        assert!(!launched_by_system(-1));
    }

    #[test]
    fn own_process_runs_from_its_own_directory() {
        let exe = std::env::current_exe().expect("取不到自己的路径");
        let exe = std::fs::canonicalize(exe).expect("取不到真实路径");
        let dir = exe.parent().expect("可执行文件总有上级目录");
        assert!(running_from(dir).is_some());
        assert_eq!(running_from(Path::new("/nonexistent/X.app")), None);
    }
}
