//! profile 的名字规则和磁盘布局，以及各样东西放在哪。
//!
//! 布局（`root` 默认是 `~/Library/Application Support/claude-profiles`）：
//!
//! ```text
//! <root>/profiles/<名字>/Claude-<名字>/                   数据目录，传给 --user-data-dir
//! <root>/profiles/<名字>/Claude-<名字>-3p/configLibrary/   关闭自更新的本地配置（Claude 按“数据目录 + -3p”去找）
//! <root>/profiles/<名字>/lock                            这个 profile 的锁文件
//! <root>/Copies.noindex/<名字>.app                       Claude 副本，文件名就是 Dock 和 Cmd-Tab 里显示的名字
//! ```
//!
//! 一个 profile 自己的东西都在 `profiles/<名字>/` 下面，所以不同名字之间不会踩到对方的 `-3p` 目录，
//! 数据目录的末级名字也各不相同。

use std::fmt;
use std::path::{Path, PathBuf};

/// 名字的字符数上限。名字会成为文件名的一部分，也会显示在 Dock 和 Cmd-Tab 里。
const MAX_NAME_CHARS: usize = 40;

const DEFAULT_ORIGINAL: &str = "/Applications/Claude.app";

pub const ENV_ROOT: &str = "CLAUDE_PROFILES_ROOT";
pub const ENV_ORIGINAL: &str = "CLAUDE_PROFILES_ORIGINAL";
pub const ENV_APPS: &str = "CLAUDE_PROFILES_APPS";

/// 东西放在哪。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// 我们自己的根目录：各 profile 的数据、副本、日志。
    pub root: PathBuf,
    /// 被克隆的原版。只读。
    pub original: PathBuf,
    /// 放包装应用的目录，用户从这里把它们拖进 Dock。
    pub apps: PathBuf,
}

impl Places {
    /// 默认位置。测试时用环境变量 `CLAUDE_PROFILES_ROOT`、`CLAUDE_PROFILES_ORIGINAL`、
    /// `CLAUDE_PROFILES_APPS` 换到别处。
    pub fn from_env() -> Result<Self, String> {
        let home = env_path("HOME")?;
        let under_home = |rest: &str| match &home {
            Some(home) => Ok(home.join(rest)),
            None => Err("HOME is not set, so there is nowhere to keep things".to_owned()),
        };
        let root = match env_path(ENV_ROOT)? {
            Some(root) => root,
            None => under_home("Library/Application Support/claude-profiles")?,
        };
        let apps = match env_path(ENV_APPS)? {
            Some(apps) => apps,
            None => under_home("Applications/Claude Profiles")?,
        };
        let original = env_path(ENV_ORIGINAL)?.unwrap_or_else(|| PathBuf::from(DEFAULT_ORIGINAL));
        Ok(Self::new(root, original, apps))
    }

    /// 已经存在的路径换成不含符号链接的真实路径。系统报上来的进程路径、打开的文件路径都是真实路径，
    /// 传给 Claude 的数据目录也要每次都是同一个写法，否则认不出“已经在运行”。
    pub fn new(root: PathBuf, original: PathBuf, apps: PathBuf) -> Self {
        Self {
            root: real(root),
            original: real(original),
            apps: real(apps),
        }
    }

    /// 某个 profile 的包装应用（用户放进 Dock 的那个）在哪。
    pub fn wrapper_path(&self, name: &str) -> PathBuf {
        self.apps.join(format!("{name}.app"))
    }

    /// 根目录刚建出来之后再取一次真实路径。
    pub fn resettled(&self) -> Self {
        Self::new(self.root.clone(), self.original.clone(), self.apps.clone())
    }
}

fn real(path: PathBuf) -> PathBuf {
    std::fs::canonicalize(&path).unwrap_or(path)
}

/// 读一个表示路径的环境变量。没设或为空算没有；设了但不是绝对路径是错误：
/// 数据目录要原样传给 Claude，相对路径到了它那边含义就变了。
pub fn env_path(key: &str) -> Result<Option<PathBuf>, String> {
    match std::env::var_os(key).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(value) => {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                Ok(Some(path))
            } else {
                Err(format!(
                    "The environment variable {key} must be an absolute path, but it is {}",
                    path.display()
                ))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    Empty,
    TooLong,
    /// 含有不能用的字符：路径分隔符、冒号（Finder 里显示成斜杠）、控制字符。
    BadChar(char),
    /// 以点或空白开头，或以空白结尾。
    BadEdge,
    /// 和原版同名，Dock 里会分不清。
    Reserved,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "it is empty"),
            Self::TooLong => write!(f, "it is longer than {MAX_NAME_CHARS} characters"),
            Self::BadChar(c) => write!(f, "it can't contain {c:?}"),
            Self::BadEdge => write!(
                f,
                "it can't start with a dot or whitespace, or end with whitespace"
            ),
            Self::Reserved => write!(f, "Claude is the name of the original"),
        }
    }
}

pub fn validate_name(name: &str) -> Result<(), NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(NameError::TooLong);
    }
    if let Some(c) = name
        .chars()
        .find(|&c| c == '/' || c == ':' || c.is_control())
    {
        return Err(NameError::BadChar(c));
    }
    if name.starts_with('.')
        || name.starts_with(char::is_whitespace)
        || name.ends_with(char::is_whitespace)
    {
        return Err(NameError::BadEdge);
    }
    if name.eq_ignore_ascii_case("claude") {
        return Err(NameError::Reserved);
    }
    Ok(())
}

/// 一个名字合法的 profile，以及它在磁盘上的各个位置。构造它不代表磁盘上已经有东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    name: String,
    root: PathBuf,
}

impl Profile {
    pub fn new(root: &Path, name: &str) -> Result<Self, NameError> {
        validate_name(name)?;
        Ok(Self {
            name: name.to_owned(),
            root: root.to_owned(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 这个 profile 自己的目录，删 profile 时整个删掉。
    pub fn dir(&self) -> PathBuf {
        self.root.join("profiles").join(&self.name)
    }

    /// 传给 `--user-data-dir` 的目录。末尾不带斜杠：Claude 是在这个字符串后面直接接 `-3p`。
    pub fn data_dir(&self) -> PathBuf {
        self.dir().join(format!("Claude-{}", self.name))
    }

    /// 放关闭自更新配置的目录。
    pub fn policy_dir(&self) -> PathBuf {
        self.dir()
            .join(format!("Claude-{}-3p", self.name))
            .join("configLibrary")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.dir().join("lock")
    }

    pub fn copy_path(&self) -> PathBuf {
        self.root
            .join("Copies.noindex")
            .join(format!("{}.app", self.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_names_are_accepted() {
        for name in ["work", "个人2", "工作1", "side project", "a.b", "x-3p"] {
            assert_eq!(validate_name(name), Ok(()), "{name}");
        }
        assert_eq!(validate_name(&"名".repeat(MAX_NAME_CHARS)), Ok(()));
    }

    #[test]
    fn unusable_names_are_rejected() {
        assert_eq!(validate_name(""), Err(NameError::Empty));
        assert_eq!(
            validate_name(&"名".repeat(MAX_NAME_CHARS + 1)),
            Err(NameError::TooLong)
        );
        assert_eq!(validate_name("a/b"), Err(NameError::BadChar('/')));
        assert_eq!(validate_name("a:b"), Err(NameError::BadChar(':')));
        assert_eq!(validate_name("a\nb"), Err(NameError::BadChar('\n')));
        for name in [".hidden", "..", " x", "x ", "\u{3000}x"] {
            assert_eq!(validate_name(name), Err(NameError::BadEdge), "{name:?}");
        }
        for name in ["Claude", "claude", "CLAUDE"] {
            assert_eq!(validate_name(name), Err(NameError::Reserved), "{name}");
        }
    }

    #[test]
    fn everything_but_the_copy_lives_in_the_profile_dir() {
        let p = Profile::new(Path::new("/r"), "工作1").expect("名字合法");
        assert_eq!(p.name(), "工作1");
        assert_eq!(p.dir(), Path::new("/r/profiles/工作1"));
        assert_eq!(p.data_dir(), Path::new("/r/profiles/工作1/Claude-工作1"));
        assert_eq!(
            p.policy_dir(),
            Path::new("/r/profiles/工作1/Claude-工作1-3p/configLibrary")
        );
        assert_eq!(p.lock_path(), Path::new("/r/profiles/工作1/lock"));
        assert_eq!(p.copy_path(), Path::new("/r/Copies.noindex/工作1.app"));
    }

    #[test]
    fn policy_dir_is_where_claude_looks() {
        // Claude 的规则：数据目录的路径字符串 + "-3p"，下面的 configLibrary。
        let p = Profile::new(Path::new("/r"), "x").expect("名字合法");
        let mut expected = p.data_dir().into_os_string();
        expected.push("-3p");
        assert_eq!(
            p.policy_dir(),
            PathBuf::from(expected).join("configLibrary")
        );
    }

    #[test]
    fn a_name_ending_in_3p_does_not_collide() {
        let a = Profile::new(Path::new("/r"), "x").expect("名字合法");
        let b = Profile::new(Path::new("/r"), "x-3p").expect("名字合法");
        assert!(!a.policy_dir().starts_with(b.data_dir()));
        assert!(!b.data_dir().starts_with(a.dir()));
    }
}
