//! 从原版克隆出一个 profile 的副本。
//!
//! 原版只读。副本从不就地修改，只整个替换：先克隆到旁边的临时位置，核对无误后再改名换上去。
//! 这样任何一步失败，原来的副本都还在原处。

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::bundle::{Bundle, Version};
use crate::procs;
use crate::tools;

#[derive(Debug)]
pub enum CloneError {
    /// 原版现在不能用来克隆。
    OriginalUnavailable(Bundle),
    /// 有进程正从这个副本运行，不能替换它。
    CopyInUse(i32),
    /// 克隆出来的东西不对：读不出版本号，或者版本和原版不一样。
    Incomplete(Bundle),
    /// 克隆出来的包没通过检查（签名不完整等）。
    FailedCheck(String),
    /// 克隆期间原版变了，多半是正赶上它在安装更新。
    OriginalChanged,
    Tool(String),
    Io(io::Error),
}

impl fmt::Display for CloneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OriginalUnavailable(state) => write!(f, "the original is {state}"),
            Self::CopyInUse(pid) => write!(f, "a process (pid {pid}) is running from this copy"),
            Self::Incomplete(state) => write!(f, "the cloned bundle is not right ({state})"),
            Self::FailedCheck(why) => write!(f, "the cloned bundle failed its check: {why}"),
            Self::OriginalChanged => write!(
                f,
                "the original changed during cloning; an update may be installing"
            ),
            Self::Tool(why) => write!(f, "{why}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

/// 用原版现在的内容换掉（或新建）`copy`，返回换上去的版本。
/// `check` 在换上去之前检查克隆出来的包，正式使用时是签名校验。
pub fn refresh(
    original: &Path,
    copy: &Path,
    check: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<Version, CloneError> {
    let before = match Bundle::read(original) {
        Bundle::Present(version) => version,
        other => return Err(CloneError::OriginalUnavailable(other)),
    };
    if let Some(pid) = procs::running_from(copy) {
        return Err(CloneError::CopyInUse(pid));
    }
    let staging = beside(copy, "new");
    let retired = beside(copy, "old");
    if let Some(parent) = copy.parent() {
        std::fs::create_dir_all(parent).map_err(CloneError::Io)?;
    }
    // 上次中途失败可能留下这两个。调用方拿着这个 profile 的锁，不会有别人同时在用它们。
    tools::remove_tree(&staging).map_err(CloneError::Io)?;
    tools::remove_tree(&retired).map_err(CloneError::Io)?;

    if let Err(e) = stage(original, &staging, &before, check) {
        let _ = tools::remove_tree(&staging);
        return Err(e);
    }
    swap_in(&staging, copy, &retired)?;
    Ok(before)
}

/// 删掉一个副本，连同克隆中途可能留下的临时目录。调用方要先确认没有进程从它运行。
pub fn remove(copy: &Path) -> io::Result<()> {
    // 副本被启动过，系统就记住了它；删之前让系统忘掉。
    // 副本已经不在了也照样说一声：它可能是被人从外面删掉的，那条登记还留着。
    // 本来就没登记过的话这条命令会失败，不要紧。
    let _ = tools::unregister(copy);
    tools::remove_tree(&beside(copy, "new"))?;
    tools::remove_tree(&beside(copy, "old"))?;
    tools::remove_tree(copy)
}

/// 和 `copy` 同一目录下的隐藏兄弟路径，比如 `x.app` → `.x.new.app`。
/// 同一目录保证在同一个卷上，改名是原子的；保留 `.app` 后缀，签名工具才把它当应用包看。
fn beside(copy: &Path, tag: &str) -> PathBuf {
    let stem = copy
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "copy".to_owned());
    let name = match copy.extension() {
        Some(extension) => format!(".{stem}.{tag}.{}", extension.to_string_lossy()),
        None => format!(".{stem}.{tag}"),
    };
    copy.with_file_name(name)
}

fn stage(
    original: &Path,
    staging: &Path,
    before: &Version,
    check: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), CloneError> {
    tools::clone_tree(original, staging).map_err(CloneError::Tool)?;
    match Bundle::read(staging) {
        Bundle::Present(version) if version == *before => {}
        other => return Err(CloneError::Incomplete(other)),
    }
    check(staging).map_err(CloneError::FailedCheck)?;
    // 克隆前后原版的版本一致，才说明克隆的不是“安装到一半”的状态。
    match Bundle::read(original) {
        Bundle::Present(after) if after == *before => Ok(()),
        _ => Err(CloneError::OriginalChanged),
    }
}

fn swap_in(staging: &Path, copy: &Path, retired: &Path) -> Result<(), CloneError> {
    let had_old = match std::fs::rename(copy, retired) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => {
            let _ = tools::remove_tree(staging);
            return Err(CloneError::Io(e));
        }
    };
    if let Err(e) = std::fs::rename(staging, copy) {
        if had_old {
            let _ = std::fs::rename(retired, copy);
        }
        let _ = tools::remove_tree(staging);
        return Err(CloneError::Io(e));
    }
    if had_old {
        // 删不掉旧的只是多占些空间，不影响启动；下次克隆前会再清一次。
        let _ = tools::remove_tree(retired);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn version(text: &str) -> Version {
        Version::parse(text).expect("测试里的版本号写错了")
    }

    fn no_check(_: &Path) -> Result<(), String> {
        Ok(())
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("列目录")
            .map(|e| {
                e.expect("读目录项")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_first_copy_is_created() {
        let dir = TestDir::new("copy-first");
        let original = dir.fake_app("Original.app", "1.0.0");
        let copy = dir.path().join("copies/x.app");
        let got = refresh(&original, &copy, &no_check).expect("克隆");
        assert_eq!(got, version("1.0.0"));
        assert_eq!(Bundle::read(&copy), Bundle::Present(version("1.0.0")));
        assert_eq!(entries(&dir.path().join("copies")), ["x.app"]);
    }

    #[test]
    fn an_existing_copy_is_replaced_whole() {
        let dir = TestDir::new("copy-replace");
        let original = dir.fake_app("Original.app", "2.0.0");
        let copy = dir.fake_app("x.app", "1.0.0");
        std::fs::write(copy.join("only-in-old-copy"), "x").expect("写文件");
        refresh(&original, &copy, &no_check).expect("克隆");
        assert_eq!(Bundle::read(&copy), Bundle::Present(version("2.0.0")));
        assert!(!tools::exists(&copy.join("only-in-old-copy")));
        assert_eq!(entries(dir.path()), ["Original.app", "x.app"]);
    }

    #[test]
    fn a_failed_check_leaves_the_old_copy_alone() {
        let dir = TestDir::new("copy-check");
        let original = dir.fake_app("Original.app", "2.0.0");
        let copy = dir.fake_app("x.app", "1.0.0");
        let error = refresh(&original, &copy, &|_| Err("签名坏了".to_owned()))
            .expect_err("检查不过应该失败");
        assert!(matches!(error, CloneError::FailedCheck(_)), "{error:?}");
        assert_eq!(Bundle::read(&copy), Bundle::Present(version("1.0.0")));
        assert_eq!(entries(dir.path()), ["Original.app", "x.app"]);
    }

    #[test]
    fn an_original_that_changes_midway_is_not_used() {
        let dir = TestDir::new("copy-midway");
        let original = dir.fake_app("Original.app", "2.0.0");
        let copy = dir.fake_app("x.app", "1.0.0");
        // 借检查这一步模拟“克隆期间原版被安装器换掉了”。
        let swap_original = |_: &Path| {
            dir.fake_app("Original.app", "3.0.0");
            Ok(())
        };
        let error = refresh(&original, &copy, &swap_original).expect_err("应该放弃这次克隆");
        assert!(matches!(error, CloneError::OriginalChanged), "{error:?}");
        assert_eq!(Bundle::read(&copy), Bundle::Present(version("1.0.0")));
        assert_eq!(entries(dir.path()), ["Original.app", "x.app"]);
    }

    #[test]
    fn an_unusable_original_is_refused_up_front() {
        let dir = TestDir::new("copy-no-original");
        let copy = dir.fake_app("x.app", "1.0.0");
        let error = refresh(&dir.path().join("Missing.app"), &copy, &no_check)
            .expect_err("没有原版应该失败");
        assert!(
            matches!(error, CloneError::OriginalUnavailable(Bundle::Missing)),
            "{error:?}"
        );
        assert_eq!(Bundle::read(&copy), Bundle::Present(version("1.0.0")));
    }

    #[test]
    fn leftovers_from_an_interrupted_run_are_cleared() {
        let dir = TestDir::new("copy-leftovers");
        let original = dir.fake_app("Original.app", "2.0.0");
        let copy = dir.fake_app("x.app", "1.0.0");
        dir.fake_app(".x.new.app", "0.0.1");
        dir.fake_app(".x.old.app", "0.0.2");
        refresh(&original, &copy, &no_check).expect("克隆");
        assert_eq!(Bundle::read(&copy), Bundle::Present(version("2.0.0")));
        assert_eq!(entries(dir.path()), ["Original.app", "x.app"]);
    }
}
