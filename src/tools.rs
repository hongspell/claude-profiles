//! 调用系统自带的工具，以及几个文件系统小操作。
//! 工具都用绝对路径（从 Dock 启动时 PATH 很短），都不经过 shell。

use std::ffi::OsString;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const CP: &str = "/bin/cp";
const CODESIGN: &str = "/usr/bin/codesign";
const OPEN: &str = "/usr/bin/open";
const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister";
const LAUNCHCTL: &str = "/bin/launchctl";

fn run(program: &str, configure: impl FnOnce(&mut Command)) -> Result<(), String> {
    let mut command = Command::new(program);
    configure(&mut command);
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    match output {
        Err(e) => Err(format!("Can't run {program}: {e}")),
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(format!(
            "{program} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// 整个目录树克隆到一个还不存在的位置。APFS 上是写时复制，不多占磁盘；别的文件系统上退化成普通复制。
pub fn clone_tree(from: &Path, to: &Path) -> Result<(), String> {
    run(CP, |c| {
        c.arg("-c").arg("-R").arg(from).arg(to);
    })
}

/// 给我们自己生成的应用包做 ad-hoc 签名。
pub fn sign_ad_hoc(bundle: &Path) -> Result<(), String> {
    run(CODESIGN, |c| {
        c.args(["--force", "--sign", "-"]).arg(bundle);
    })
}

/// 检查一个应用包的签名是否完整。克隆出来的副本要过这一关：
/// 签名坏了，钥匙串就不认它，已登录的数据也解不开。
pub fn verify_signature(bundle: &Path) -> Result<(), String> {
    run(CODESIGN, |c| {
        c.args(["--verify", "--strict"]).arg(bundle);
    })
}

/// 让 LaunchServices 登记（或重新登记）一个应用包。
/// 单元测试里什么都不做，免得把临时目录里的假应用记进系统的数据库。
pub fn register(bundle: &Path) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    run(LSREGISTER, |c| {
        c.arg("-f").arg(bundle);
    })
}

/// 让 LaunchServices 忘掉一个应用包，连同它里面嵌套的应用。
/// Claude 运行时，系统会把副本里的辅助应用（`Claude Helper.app`）也登记上；只注销外层的话，那一条会留下。
pub fn unregister(bundle: &Path) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    run(LSREGISTER, |c| {
        c.arg("-u").arg("-R").arg(bundle);
    })
}

/// 经 LaunchServices 强制启动一个新实例并带上参数。
/// 不强制的话，这个包已有实例时参数会被丢掉。
pub fn open_new_instance(bundle: &Path, args: &[OsString]) -> Result<(), String> {
    run(OPEN, |c| {
        c.arg("-n").arg("-a").arg(bundle).arg("--args").args(args);
    })
}

/// 把这个包已有的实例切到前台。万一它恰好不在了，会带着这些参数启动一个。
pub fn open_existing(bundle: &Path, args: &[OsString]) -> Result<(), String> {
    run(OPEN, |c| {
        c.arg("-a").arg(bundle).arg("--args").args(args);
    })
}

/// 把一条链接递给这个包正在运行的实例。万一它恰好不在了，会带着这些参数启动一个再递。
/// 调用方保证 `url` 不以 `-` 开头（检查过协议名的链接都不会）。
#[allow(dead_code)] // 只有界面程序（路由）用
pub fn open_url_in(bundle: &Path, url: &str, args: &[OsString]) -> Result<(), String> {
    run(OPEN, |c| {
        c.arg("-a").arg(bundle).arg(url);
        if !args.is_empty() {
            c.arg("--args").args(args);
        }
    })
}

/// 一段代码是哪个团队签的。`target` 是应用包的路径，或者 `+<pid>`（正在运行的进程）。
/// 没签名、临时签名（ad-hoc）、查不了，都是 `None`。
#[allow(dead_code)] // 只有界面程序（路由）用
pub fn signing_team(target: &std::ffi::OsStr) -> Option<String> {
    let output = Command::new(CODESIGN)
        .args(["-d", "--verbose=2"])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_team(&String::from_utf8_lossy(&output.stderr))
}

fn parse_team(described: &str) -> Option<String> {
    let team = described
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))?
        .trim();
    (!team.is_empty() && team != "not set").then(|| team.to_owned())
}

/// 一个正在运行的进程，它的代码签名此刻是不是还有效（没有被改过）。
#[allow(dead_code)] // 只有界面程序（路由）用
pub fn running_code_is_valid(pid: i32) -> bool {
    run(CODESIGN, |c| {
        c.arg("--verify").arg(format!("+{pid}"));
    })
    .is_ok()
}

/// 界面程序的文件名。它总是和这个程序放在同一个目录里：编译目录、包装应用的 `Contents/MacOS`、
/// 后台助手的 `<root>/bin`。
pub const UI_PROGRAM: &str = "claude-profiles-ui";

/// 旁边的界面程序。没有的话说清楚去哪找过。
pub fn ui_program() -> Result<PathBuf, String> {
    let me =
        std::env::current_exe().map_err(|e| format!("Can't find this program's own path: {e}"))?;
    let program = me.with_file_name(UI_PROGRAM);
    if program.is_file() {
        Ok(program)
    } else {
        Err(format!("Can't find the UI program {}", program.display()))
    }
}

/// 用系统默认的程序打开一个文件（日志文件会在“控制台”里打开）。
// 只有界面程序（`claude-profiles-ui`）用到。
#[allow(dead_code)]
pub fn open_file(path: &Path) -> Result<(), String> {
    run(OPEN, |c| {
        c.arg(path);
    })
}

/// 把一个任务文件装载进 launchd 的某个域（`gui/<uid>` 是当前用户的图形会话）。
/// 单元测试里什么都不做：测试不该往系统里装任务。
pub fn launchd_bootstrap(domain: &str, plist: &Path) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    run(LAUNCHCTL, |c| {
        c.arg("bootstrap").arg(domain).arg(plist);
    })
}

/// 把一个任务从 launchd 里卸掉（`target` 形如 `gui/<uid>/<标签>`）。它在跑的话会被结束。
pub fn launchd_bootout(target: &str) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    run(LAUNCHCTL, |c| {
        c.arg("bootout").arg(target);
    })
}

/// launchd 里现在有没有这个任务。
pub fn launchd_loaded(target: &str) -> bool {
    if cfg!(test) {
        return false;
    }
    run(LAUNCHCTL, |c| {
        c.arg("print").arg(target);
    })
    .is_ok()
}

/// 建一个只有自己能进的目录（0700），连同缺的上级目录。已经有了不算错，也不改它现有的权限。
pub fn private_dir(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// 删掉一棵目录树；本来就没有不算错。
pub fn remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// 路径上有没有东西（不跟随符号链接）。
pub fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// 非阻塞地拿一把独占的文件锁。别人拿着时返回 `Ok(None)`。
/// 返回的文件关掉（或进程退出）时锁自动放开，所以崩溃不会留下死锁。
pub fn try_lock(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn a_lock_is_exclusive_until_dropped() {
        let dir = TestDir::new("tools-lock");
        let path = dir.path().join("lock");
        let first = try_lock(&path)
            .expect("拿锁出错")
            .expect("第一次应该拿得到");
        assert!(try_lock(&path).expect("拿锁出错").is_none());
        drop(first);
        assert!(try_lock(&path).expect("拿锁出错").is_some());
    }

    #[test]
    fn a_tree_is_cloned_and_removed() {
        let dir = TestDir::new("tools-clone");
        let from = dir.fake_app("A.app", "1.2.3");
        let to = dir.path().join("B.app");
        clone_tree(&from, &to).expect("克隆失败");
        assert!(exists(&to.join("Contents/Info.plist")));
        remove_tree(&to).expect("删除失败");
        assert!(!exists(&to));
        remove_tree(&to).expect("删不存在的东西不该算错");
    }

    #[test]
    fn the_signing_team_is_read_from_codesign_output() {
        let signed = "Executable=/x\nIdentifier=com.example\nTeamIdentifier=ABCDE12345\nSealed Resources=none\n";
        assert_eq!(parse_team(signed), Some("ABCDE12345".to_owned()));
        assert_eq!(
            parse_team("Signature=adhoc\nTeamIdentifier=not set\n"),
            None
        );
        assert_eq!(parse_team("Identifier=x\n"), None);
        // 测试程序自己是临时签名或者没签名的：没有团队。
        let me = std::env::current_exe().expect("取不到自己的路径");
        assert_eq!(signing_team(me.as_os_str()), None);
    }

    #[test]
    fn a_failing_tool_reports_why() {
        let dir = TestDir::new("tools-fail");
        let error = clone_tree(&dir.path().join("missing"), &dir.path().join("x"))
            .expect_err("克隆不存在的东西应该失败");
        assert!(error.contains("/bin/cp"), "{error}");
    }
}
