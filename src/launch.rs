//! 启动一个 profile 之前的决策。
//!
//! 分成两步：`observe` 去看现在的事实（只读），`decide` 是纯函数，把事实映射成一个动作。
//! 这样每种情况都能用单元测试覆盖，不需要真的启动 Claude。

use std::fmt;
use std::path::Path;

use crate::bundle::Bundle;
use crate::procs;
use crate::profile::Profile;

/// 启动前看到的事实。正式启动时要在拿到这个 profile 的锁之后再看，否则两个启动器会看到同一份“没人在跑”。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// 已经有 Claude 主进程在用这个 profile 的数据目录。
    pub running: Option<i32>,
    /// 这个 profile 的副本。
    pub copy: Bundle,
    /// 被克隆的原版（`/Applications/Claude.app`）。只有它会自更新。
    pub original: Bundle,
}

/// 要做的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// 已经在运行：只把它切到前台，别的什么都不动。
    Activate(i32),
    /// 用现有的副本启动。
    Launch,
    /// 先从原版重新克隆副本，再启动。
    CloneThenLaunch,
    /// 不启动。
    Refuse(Refusal),
}

/// 不启动的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// 副本不能用，原版也不能用来克隆：没有东西可以启动。
    NoUsableBundle,
}

pub fn observe(profile: &Profile, original: &Path) -> Observed {
    Observed {
        running: procs::running_with_data_dir(&profile.data_dir()),
        copy: Bundle::read(&profile.copy_path()),
        original: Bundle::read(original),
    }
}

/// 根据看到的事实决定怎么启动。
///
/// 背景：副本自己不更新，原版更新之后，
/// 各个 profile 靠这里在下次启动时换上新版本。
pub fn decide(seen: &Observed) -> Decision {
    // 正在运行的 profile 只激活，绝不动它的副本。
    if let Some(pid) = seen.running {
        return Decision::Activate(pid);
    }

    match (&seen.copy, &seen.original) {
        // 原版已经是更新的版本：这个 profile 借这次启动换上去。
        (Bundle::Present(copy), Bundle::Present(original)) if copy < original => {
            Decision::CloneThenLaunch
        }
        // 副本是好的，其余情况都直接用它：
        // 版本相同；副本反而更新（关闭自更新失效，或原版被回退）时不降级；
        // 原版一时不可用也不妨碍——我们不管原版，只负责副本。
        (Bundle::Present(_), _) => Decision::Launch,
        // 副本没有或者不完整，原版可用：克隆一份新的。
        (Bundle::Missing | Bundle::Unreadable, Bundle::Present(_)) => Decision::CloneThenLaunch,
        (Bundle::Missing | Bundle::Unreadable, Bundle::Missing | Bundle::Unreadable) => {
            Decision::Refuse(Refusal::NoUsableBundle)
        }
    }
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Activate(pid) => write!(
                f,
                "Already running (pid {pid}); only bringing it to the front"
            ),
            Self::Launch => write!(f, "Starting with the existing copy"),
            Self::CloneThenLaunch => {
                write!(f, "Cloning the copy again from the original, then starting")
            }
            Self::Refuse(why) => write!(f, "Not starting: {why}"),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoUsableBundle => write!(
                f,
                "The copy is unusable, and the original can't be used to clone a new one"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::Version;

    const OLD: &str = "7.37095.0";
    const NEW: &str = "18.19841.1";

    fn present(version: &str) -> Bundle {
        Bundle::Present(Version::parse(version).expect("测试里的版本号写错了"))
    }

    fn idle(copy: Bundle, original: Bundle) -> Observed {
        Observed {
            running: None,
            copy,
            original,
        }
    }

    fn every_bundle_state() -> Vec<Bundle> {
        vec![
            Bundle::Missing,
            Bundle::Unreadable,
            present(OLD),
            present(NEW),
        ]
    }

    #[test]
    fn a_running_profile_is_only_activated() {
        for copy in every_bundle_state() {
            for original in every_bundle_state() {
                let seen = Observed {
                    running: Some(42),
                    copy: copy.clone(),
                    original,
                };
                assert_eq!(decide(&seen), Decision::Activate(42), "{seen:?}");
            }
        }
    }

    #[test]
    fn a_missing_copy_is_cloned_from_the_original() {
        for original in [present(OLD), present(NEW)] {
            let seen = idle(Bundle::Missing, original);
            assert_eq!(decide(&seen), Decision::CloneThenLaunch, "{seen:?}");
        }
    }

    #[test]
    fn a_copy_at_the_same_version_is_launched_as_is() {
        for version in [OLD, NEW] {
            let seen = idle(present(version), present(version));
            assert_eq!(decide(&seen), Decision::Launch, "{seen:?}");
        }
    }

    /// 原版更新之后，其他 profile 下次启动就换上新版本。
    #[test]
    fn an_older_copy_is_recloned() {
        let seen = idle(present(OLD), present(NEW));
        assert_eq!(decide(&seen), Decision::CloneThenLaunch);
    }

    /// 用户定的：副本比原版新时不降级。
    #[test]
    fn a_newer_copy_is_not_downgraded() {
        let seen = idle(present(NEW), present(OLD));
        assert_eq!(decide(&seen), Decision::Launch);
    }

    /// 用户定的：我们不管原版；原版不可用（比如正赶上安装器在替换它）时副本能用就用。
    #[test]
    fn a_good_copy_is_used_when_the_original_is_unavailable() {
        for copy in [present(OLD), present(NEW)] {
            for original in [Bundle::Missing, Bundle::Unreadable] {
                let seen = idle(copy.clone(), original);
                assert_eq!(decide(&seen), Decision::Launch, "{seen:?}");
            }
        }
    }

    /// 用户定的：副本不完整就从原版修复。
    #[test]
    fn a_broken_copy_is_repaired_from_the_original() {
        for original in [present(OLD), present(NEW)] {
            let seen = idle(Bundle::Unreadable, original);
            assert_eq!(decide(&seen), Decision::CloneThenLaunch, "{seen:?}");
        }
    }

    #[test]
    fn with_no_usable_copy_and_no_usable_original_nothing_is_launched() {
        for copy in [Bundle::Missing, Bundle::Unreadable] {
            for original in [Bundle::Missing, Bundle::Unreadable] {
                let seen = idle(copy.clone(), original);
                assert_eq!(
                    decide(&seen),
                    Decision::Refuse(Refusal::NoUsableBundle),
                    "{seen:?}"
                );
            }
        }
    }
}
