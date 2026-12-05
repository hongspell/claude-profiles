//! 事后检查：关闭副本自更新有没有失效。
//!
//! 关闭靠的是一条给企业部署用的配置通道，以后的版本可能把它改掉。所以不能只看“配置写了没有”，还要看结果。
//! 三个信号：
//!
//! 1. Claude 的安装器被叫来更新我们的副本：它的状态文件的目标是这个副本，而且写在我们克隆之后；
//! 2. 副本的版本不是我们克隆时记下的那个；
//! 3. 数据目录里有 Claude 在“退出并安装”之前留下的标记。
//!
//! 和启动决策一样分两步：`observe` 只读地收集事实，`examine` 是纯函数。

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::bundle::{Bundle, Version};
use crate::log::Log;
use crate::profile::{self, Places, Profile};

pub const ENV_INSTALLER_STATE: &str = "CLAUDE_PROFILES_INSTALLER_STATE";

/// 安装器（ShipIt）的状态文件。名字是 plist，内容是 JSON。
/// 所有 Claude（原版和各个副本）共用这一份，因为它们的包标识符相同。
const DEFAULT_INSTALLER_STATE: &str =
    "Library/Caches/com.anthropic.claudefordesktop.ShipIt/ShipItState.plist";

/// 记着“这个副本是我们克隆的哪个版本”的文件，在 profile 自己的目录里。它的修改时间就是克隆的时刻。
const RECORD: &str = "copy-version";

/// Claude 在“退出并安装”之前写在数据目录里的标记，下次启动时它自己读出并删掉。
const MARKER: &str = "update-attempt";

/// 去哪里找这些事实。平时用默认位置，测试时用环境变量换成模拟的状态文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources {
    pub installer_state: Option<PathBuf>,
}

impl Sources {
    pub fn from_env() -> Result<Self, String> {
        let installer_state = match profile::env_path(ENV_INSTALLER_STATE)? {
            Some(path) => Some(path),
            None => profile::env_path("HOME")?.map(|home| home.join(DEFAULT_INSTALLER_STATE)),
        };
        Ok(Self { installer_state })
    }
}

/// 我们上一次克隆这个副本时记下的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cloned {
    pub version: Version,
    pub at: Option<SystemTime>,
}

/// 安装器的状态文件里写的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallerState {
    /// 它要替换的那个应用包。
    pub target: PathBuf,
    pub written: Option<SystemTime>,
}

/// 更新标记里写的版本号，读不出来的那一项是 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub from: Option<String>,
    pub to: Option<String>,
}

/// 检查时看到的事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub copy_path: PathBuf,
    pub copy: Bundle,
    /// 没有记录（很早的版本建的 profile，或者副本从没克隆成）时是 `None`。
    pub cloned: Option<Cloned>,
    /// 没有状态文件、或者读不懂时是 `None`。
    pub installer: Option<InstallerState>,
    pub marker: Option<Marker>,
}

/// 检查出来的问题。每一条都说明“关闭自更新”可能没有起作用，或者有人动过副本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    /// 安装器被叫来更新这个副本。
    InstallerTargetsCopy,
    /// 副本的版本不是我们克隆时的那个。
    CopyChanged { cloned: Version, now: Version },
    /// Claude 自己发起过“退出并安装”。
    UpdateAttempted(Marker),
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InstallerTargetsCopy => write!(
                f,
                "Auto-update is no longer blocked: Claude's installer was asked to update this copy (its state file targets the copy and was written after the copy was cloned)"
            ),
            Self::CopyChanged { cloned, now } if now > cloned => write!(
                f,
                "Auto-update is no longer blocked: the copy updated itself (cloned {cloned}, now {now})"
            ),
            Self::CopyChanged { cloned, now } => {
                write!(f, "The copy was replaced (cloned {cloned}, now {now})")
            }
            Self::UpdateAttempted(marker) => {
                let side = |version: &Option<String>| version.as_deref().unwrap_or("?").to_owned();
                write!(
                    f,
                    "Auto-update is no longer blocked: Claude left a pending-update marker in the data folder ({} → {})",
                    side(&marker.from),
                    side(&marker.to)
                )
            }
        }
    }
}

impl Finding {
    /// 菜单栏菜单里的说法。菜单是英文的；括号里的细节菜单行里不显示，鼠标停上去才看得到。
    // 只有界面程序（`claude-profiles-ui`）用到。
    #[allow(dead_code)]
    pub fn menu_text(&self) -> String {
        match self {
            Self::InstallerTargetsCopy => "Auto-update is no longer blocked: Claude's installer \
                 was asked to update this copy (its state file targets the copy and was written \
                 after the copy was cloned)"
                .to_owned(),
            Self::CopyChanged { cloned, now } if now > cloned => format!(
                "Auto-update is no longer blocked: the copy updated itself (cloned {cloned}, now {now})"
            ),
            Self::CopyChanged { cloned, now } => {
                format!("The copy was replaced (cloned {cloned}, now {now})")
            }
            Self::UpdateAttempted(marker) => {
                let side = |version: &Option<String>| version.as_deref().unwrap_or("?").to_owned();
                format!(
                    "Auto-update is no longer blocked: Claude left a pending-update marker in the data folder ({} → {})",
                    side(&marker.from),
                    side(&marker.to)
                )
            }
        }
    }
}

/// 根据看到的事实判断有没有问题。没有问题时返回空。
pub fn examine(facts: &Facts) -> Vec<Finding> {
    let mut found = Vec::new();
    if let Some(installer) = &facts.installer
        && same_place(&installer.target, &facts.copy_path)
        && !predates_clone(installer, facts.cloned.as_ref())
    {
        found.push(Finding::InstallerTargetsCopy);
    }
    // 副本不在或者读不出版本不算在这里：那是“包不完整”，启动时会从原版修复。
    if let (Some(cloned), Bundle::Present(now)) = (&facts.cloned, &facts.copy)
        && *now != cloned.version
    {
        found.push(Finding::CopyChanged {
            cloned: cloned.version.clone(),
            now: now.clone(),
        });
    }
    if let Some(marker) = &facts.marker {
        found.push(Finding::UpdateAttempted(marker.clone()));
    }
    found
}

/// 状态文件是在我们克隆这个副本之前写的：那是旧账，重新克隆已经把它盖过去了。
/// 两个时刻有一个不知道，就不敢说它是旧账。
fn predates_clone(installer: &InstallerState, cloned: Option<&Cloned>) -> bool {
    match (installer.written, cloned.and_then(|cloned| cloned.at)) {
        (Some(written), Some(cloned_at)) => written <= cloned_at,
        _ => false,
    }
}

/// 两个路径是不是同一个地方。存在的话比真实路径（状态文件里的路径可能经过符号链接），否则按写法比。
fn same_place(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// 只读地收集一个 profile 的事实。
pub fn observe(profile: &Profile, sources: &Sources) -> Facts {
    Facts {
        copy_path: profile.copy_path(),
        copy: Bundle::read(&profile.copy_path()),
        cloned: recorded_clone(profile),
        installer: installer_state(sources),
        marker: read_marker(&profile.data_dir().join(MARKER)),
    }
}

/// 安装器的状态文件现在写着什么。没有这个文件、或者读不懂时是 `None`。
pub fn installer_state(sources: &Sources) -> Option<InstallerState> {
    sources
        .installer_state
        .as_deref()
        .and_then(read_installer_state)
}

/// 收集并判断。
pub fn check(profile: &Profile, sources: &Sources) -> Vec<Finding> {
    examine(&observe(profile, sources))
}

/// Claude 退出时该报哪些：运行期间新出现的问题，加上更新标记。
///
/// 标记单独对待：它是 Claude 在这次运行里留下的。启动时就算见过内容相同的，那也是上一次的——
/// Claude 启动时自己会把它删掉——所以不能因为“启动时就有”而不报。
pub fn new_at_exit(before: &[Finding], after: Vec<Finding>) -> Vec<Finding> {
    after
        .into_iter()
        .filter(|finding| {
            matches!(finding, Finding::UpdateAttempted(_)) || !before.contains(finding)
        })
        .collect()
}

/// 把问题记下来：这个 profile 自己的日志里一行，全局的告警记录里一行。
pub fn announce(places: &Places, name: &str, findings: &[Finding], log: &Log) {
    let alerts = Log::alerts(places);
    for finding in findings {
        log.line(format_args!("Alert: {finding}"));
        alerts.line(format_args!("{name}: {finding}"));
    }
}

fn record_path(profile: &Profile) -> PathBuf {
    profile.dir().join(RECORD)
}

/// 记下“这个副本现在是我们克隆的这个版本”。先写到旁边再改名，免得留下半个文件。
pub fn record_clone(profile: &Profile, version: &Version) -> io::Result<()> {
    let path = record_path(profile);
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, format!("{version}\n"))?;
    std::fs::rename(&temporary, &path)
}

pub fn recorded_clone(profile: &Profile) -> Option<Cloned> {
    let path = record_path(profile);
    let version = Version::parse(&std::fs::read_to_string(&path).ok()?)?;
    let at = path.metadata().and_then(|meta| meta.modified()).ok();
    Some(Cloned { version, at })
}

/// 副本删掉之后，记录也不再有意义。本来就没有不算错。
pub fn forget_clone(profile: &Profile) -> io::Result<()> {
    match std::fs::remove_file(record_path(profile)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// 副本没有克隆记录时（很早的版本建的 profile），把它现在的版本当作基准记下来。返回记下的版本。
pub fn adopt_baseline(profile: &Profile) -> Option<Version> {
    if recorded_clone(profile).is_some() {
        return None;
    }
    match Bundle::read(&profile.copy_path()) {
        Bundle::Present(version) => record_clone(profile, &version).ok().map(|()| version),
        _ => None,
    }
}

fn read_installer_state(path: &Path) -> Option<InstallerState> {
    let text = std::fs::read_to_string(path).ok()?;
    let target = path_from_file_url(&top_level_string(&text, "targetBundleURL")?)?;
    let written = path.metadata().and_then(|meta| meta.modified()).ok();
    Some(InstallerState { target, written })
}

fn read_marker(path: &Path) -> Option<Marker> {
    // 只要这个文件在，就说明 Claude 走到了“退出并安装”这一步；内容读不懂也算。
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(Marker {
        from: top_level_string(&text, "fromVersion"),
        to: top_level_string(&text, "toVersion"),
    })
}

/// `file:///a%20b/X.app/` → `/a b/X.app`。不是本机文件的 URL 返回 `None`。
fn path_from_file_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let mut bytes = Vec::with_capacity(rest.len());
    let mut input = rest.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = hex_digit(input.next()?)?;
            let low = hex_digit(input.next()?)?;
            bytes.push(high * 16 + low);
        } else {
            bytes.push(byte);
        }
    }
    // 应用包是目录，URL 末尾带着斜杠。
    while bytes.len() > 1 && bytes.last() == Some(&b'/') {
        bytes.pop();
    }
    if bytes.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 取一个 JSON 对象最外层某个键的字符串值。
///
/// 只为读安装器的状态文件和更新标记这两个很小的文件，不是通用的解析器：文本不是一个对象、
/// 没有这个键、或者值不是字符串，都返回 `None`。嵌套的值会被正确地跳过，字符串值里出现键名不会被认错。
fn top_level_string(text: &str, key: &str) -> Option<String> {
    let mut scan = Scan { rest: text };
    scan.space();
    scan.eat('{')?;
    loop {
        scan.space();
        let name = scan.string()?;
        scan.space();
        scan.eat(':')?;
        scan.space();
        if name == key {
            return scan.string();
        }
        scan.skip_value()?;
        scan.space();
        scan.eat(',')?;
    }
}

struct Scan<'a> {
    rest: &'a str,
}

impl Scan<'_> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn eat(&mut self, wanted: char) -> Option<()> {
        self.rest = self.rest.strip_prefix(wanted)?;
        Some(())
    }

    fn next(&mut self) -> Option<char> {
        let mut chars = self.rest.chars();
        let c = chars.next()?;
        self.rest = chars.as_str();
        Some(c)
    }

    /// 一个 JSON 字符串，返回解开转义之后的内容。
    fn string(&mut self) -> Option<String> {
        self.eat('"')?;
        let mut out = String::new();
        loop {
            match self.next()? {
                '"' => return Some(out),
                '\\' => match self.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'u' => out.push(self.escaped_unicode()?),
                    // `\"`、`\\`、`\/`：就是后面那个字符本身。
                    c @ ('"' | '\\' | '/') => out.push(c),
                    _ => return None,
                },
                c => out.push(c),
            }
        }
    }

    /// `\u` 后面的四位十六进制；超出基本平面的字符是连着两个 `\uXXXX`。
    fn escaped_unicode(&mut self) -> Option<char> {
        let first = self.hex4()?;
        if !(0xD800..0xDC00).contains(&first) {
            return char::from_u32(first);
        }
        self.eat('\\')?;
        self.eat('u')?;
        let second = self.hex4()?;
        if !(0xDC00..0xE000).contains(&second) {
            return None;
        }
        char::from_u32(0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00))
    }

    fn hex4(&mut self) -> Option<u32> {
        let digits = self.rest.get(..4)?;
        // `from_str_radix` 自己会接受前面的加号，这里只认四位十六进制数字。
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        self.rest = &self.rest[4..];
        Some(value)
    }

    /// 跳过一个值，不管它是什么。
    fn skip_value(&mut self) -> Option<()> {
        match self.rest.chars().next()? {
            '"' => self.string().map(|_| ()),
            '{' | '[' => {
                let mut depth = 0usize;
                loop {
                    match self.rest.chars().next()? {
                        '"' => {
                            self.string()?;
                        }
                        c => {
                            self.next();
                            match c {
                                '{' | '[' => depth += 1,
                                '}' | ']' => {
                                    depth -= 1;
                                    if depth == 0 {
                                        return Some(());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            // 数字、true、false、null：一直到下一个分隔符。
            _ => {
                let end = self
                    .rest
                    .find(|c: char| c == ',' || c == '}' || c == ']' || c.is_whitespace())
                    .unwrap_or(self.rest.len());
                if end == 0 {
                    return None;
                }
                self.rest = &self.rest[end..];
                Some(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;
    use std::time::Duration;

    fn v(text: &str) -> Version {
        Version::parse(text).expect("测试里的版本号写错了")
    }

    const COPY: &str = "/r/Copies.noindex/x.app";

    fn at(secs: u64) -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }

    /// 一切正常时的事实：副本是我们在时刻 100 克隆的 2.0.0，没有安装器状态，没有标记。
    fn healthy() -> Facts {
        Facts {
            copy_path: PathBuf::from(COPY),
            copy: Bundle::Present(v("2.0.0")),
            cloned: Some(Cloned {
                version: v("2.0.0"),
                at: at(100),
            }),
            installer: None,
            marker: None,
        }
    }

    fn installer(target: &str, written: Option<SystemTime>) -> Option<InstallerState> {
        Some(InstallerState {
            target: PathBuf::from(target),
            written,
        })
    }

    #[test]
    fn a_healthy_profile_has_no_findings() {
        assert_eq!(examine(&healthy()), []);
    }

    #[test]
    fn an_installer_armed_for_someone_else_is_not_our_problem() {
        // 现在本机的真实情况：状态文件指向原版。指向别的工具的副本、指向同名的别处，也都不算。
        for target in [
            "/Applications/Claude.app",
            "/Users/u/Library/Application Support/Other-Tool/Copies.noindex/x.app",
            "/r/Copies.noindex/x.app.bak",
            "/r/Copies.noindex/y.app",
        ] {
            let facts = Facts {
                installer: installer(target, at(200)),
                ..healthy()
            };
            assert_eq!(examine(&facts), [], "{target}");
        }
    }

    #[test]
    fn an_installer_armed_for_our_copy_is_a_finding() {
        let facts = Facts {
            installer: installer(COPY, at(200)),
            ..healthy()
        };
        assert_eq!(examine(&facts), [Finding::InstallerTargetsCopy]);
    }

    #[test]
    fn an_installer_state_older_than_our_clone_is_stale() {
        // 状态文件写于 50，我们在 100 重新克隆过：旧账，不报。正好同一时刻也按旧账算。
        for written in [50, 100] {
            let facts = Facts {
                installer: installer(COPY, at(written)),
                ..healthy()
            };
            assert_eq!(examine(&facts), [], "{written}");
        }
    }

    #[test]
    fn unknown_times_are_not_assumed_stale() {
        let no_state_time = Facts {
            installer: installer(COPY, None),
            ..healthy()
        };
        assert_eq!(examine(&no_state_time), [Finding::InstallerTargetsCopy]);

        let no_record = Facts {
            installer: installer(COPY, at(50)),
            cloned: None,
            ..healthy()
        };
        assert_eq!(examine(&no_record), [Finding::InstallerTargetsCopy]);
    }

    #[test]
    fn a_copy_that_changed_by_itself_is_a_finding() {
        let newer = Facts {
            copy: Bundle::Present(v("3.0.0")),
            ..healthy()
        };
        let found = examine(&newer);
        assert_eq!(
            found,
            [Finding::CopyChanged {
                cloned: v("2.0.0"),
                now: v("3.0.0"),
            }]
        );
        assert!(
            found[0].to_string().contains("updated itself"),
            "{}",
            found[0]
        );

        let older = Facts {
            copy: Bundle::Present(v("1.0.0")),
            ..healthy()
        };
        let found = examine(&older);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].to_string().contains("was replaced"),
            "{}",
            found[0]
        );
    }

    #[test]
    fn a_missing_or_broken_copy_is_left_to_the_launch_decision() {
        for copy in [Bundle::Missing, Bundle::Unreadable] {
            let facts = Facts { copy, ..healthy() };
            assert_eq!(examine(&facts), []);
        }
        // 没有记录就没法说它变没变。
        let unrecorded = Facts {
            cloned: None,
            copy: Bundle::Present(v("9.9.9")),
            ..healthy()
        };
        assert_eq!(examine(&unrecorded), []);
    }

    #[test]
    fn an_update_marker_is_a_finding_and_findings_add_up() {
        let marker = Marker {
            from: Some("2.0.0".to_owned()),
            to: None,
        };
        let facts = Facts {
            marker: Some(marker.clone()),
            installer: installer(COPY, at(200)),
            copy: Bundle::Present(v("3.0.0")),
            ..healthy()
        };
        let found = examine(&facts);
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[2], Finding::UpdateAttempted(marker));
        assert!(found[2].to_string().contains("2.0.0 → ?"), "{}", found[2]);
    }

    #[test]
    fn at_exit_only_what_is_new_is_reported_except_the_marker() {
        let marker = Finding::UpdateAttempted(Marker {
            from: Some("2.0.0".to_owned()),
            to: Some("3.0.0".to_owned()),
        });
        let changed = Finding::CopyChanged {
            cloned: v("2.0.0"),
            now: v("3.0.0"),
        };
        // 启动时就有的老问题不重复报；运行期间新出现的报。
        assert_eq!(
            new_at_exit(
                std::slice::from_ref(&changed),
                vec![changed.clone(), Finding::InstallerTargetsCopy]
            ),
            [Finding::InstallerTargetsCopy]
        );
        // 标记哪怕和启动时见过的一模一样也报。
        assert_eq!(
            new_at_exit(
                &[changed.clone(), marker.clone()],
                vec![changed, marker.clone()]
            ),
            [marker]
        );
        assert_eq!(new_at_exit(&[], Vec::new()), []);
    }

    #[test]
    fn top_level_strings_are_extracted() {
        // 真实的状态文件长这样（`/` 被转义）。
        let real = r#"{"launchAfterInstallation":true,"updateBundleURL":"file:\/\/\/Users\/u\/Library\/Caches\/x\/update.P6\/Claude.app\/","useUpdateBundleName":true,"bundleIdentifier":"com.anthropic.claudefordesktop","targetBundleURL":"file:\/\/\/Applications\/Claude.app\/"}"#;
        assert_eq!(
            top_level_string(real, "targetBundleURL").as_deref(),
            Some("file:///Applications/Claude.app/")
        );
        assert_eq!(
            top_level_string(real, "bundleIdentifier").as_deref(),
            Some("com.anthropic.claudefordesktop")
        );
        assert_eq!(top_level_string(real, "launchAfterInstallation"), None);
        assert_eq!(top_level_string(real, "nope"), None);
    }

    #[test]
    fn nested_values_and_lookalike_text_do_not_confuse_the_scan() {
        let text = r#" { "a" : { "target" : "inner", "list" : [ 1, "]", { "x": "}" } ] } ,
            "note" : "\"target\":\"fake\"", "n": -1.5e3, "t": null,
            "target" : "outer 中😀\n" } "#;
        assert_eq!(
            top_level_string(text, "target").as_deref(),
            Some("outer 中😀\n")
        );
        assert_eq!(
            top_level_string(text, "note").as_deref(),
            Some("\"target\":\"fake\"")
        );
    }

    #[test]
    fn broken_json_yields_nothing() {
        for text in [
            "",
            "[]",
            "bplist00",
            r#"{"target""#,
            r#"{"target":"unterminated"#,
            r#"{"target":"bad \x escape"}"#,
            r#"{"target":"lone \ud83d surrogate"}"#,
            r#"{"a":1 "target":"missing comma"}"#,
            r#"{"a":{"unclosed":1, "target":"x"}"#,
        ] {
            assert_eq!(top_level_string(text, "target"), None, "{text:?}");
        }
    }

    #[test]
    fn file_urls_become_paths() {
        assert_eq!(
            path_from_file_url("file:///Applications/Claude.app/"),
            Some(PathBuf::from("/Applications/Claude.app"))
        );
        assert_eq!(
            path_from_file_url(
                "file:///Users/u/Library/Application%20Support/r/Copies.noindex/%E5%B7%A5%E4%BD%9C1.app/"
            ),
            Some(PathBuf::from(
                "/Users/u/Library/Application Support/r/Copies.noindex/工作1.app"
            ))
        );
        assert_eq!(
            path_from_file_url("file://localhost/a/b"),
            Some(PathBuf::from("/a/b"))
        );
        for bad in [
            "https://example.com/x",
            "file://server/share",
            "file:///a%2",
            "file:///a%zz",
            "file:///a%00b",
            "/plain/path",
        ] {
            assert_eq!(path_from_file_url(bad), None, "{bad}");
        }
    }

    fn profile_in(dir: &TestDir) -> Profile {
        let profile = Profile::new(dir.path(), "x").expect("名字合法");
        std::fs::create_dir_all(profile.dir()).expect("建目录");
        profile
    }

    fn state_for(dir: &TestDir, target: &Path) -> Sources {
        let path = dir.path().join("ShipItState.plist");
        let url = format!("file://{}/", target.display()).replace('/', "\\/");
        std::fs::write(
            &path,
            format!(r#"{{"launchAfterInstallation":true,"targetBundleURL":"{url}"}}"#),
        )
        .expect("写状态文件");
        Sources {
            installer_state: Some(path),
        }
    }

    #[test]
    fn the_clone_record_round_trips() {
        let dir = TestDir::new("audit-record");
        let profile = profile_in(&dir);
        assert_eq!(recorded_clone(&profile), None);
        record_clone(&profile, &v("18.19841.1")).expect("写记录");
        let cloned = recorded_clone(&profile).expect("读记录");
        assert_eq!(cloned.version, v("18.19841.1"));
        assert!(cloned.at.is_some());
        forget_clone(&profile).expect("删记录");
        forget_clone(&profile).expect("再删一次不该算错");
        assert_eq!(recorded_clone(&profile), None);
    }

    #[test]
    fn a_baseline_is_adopted_only_when_there_is_no_record() {
        let dir = TestDir::new("audit-baseline");
        let profile = profile_in(&dir);
        assert_eq!(adopt_baseline(&profile), None, "没有副本就没有基准");

        let made = dir.fake_app("made.app", "2.0.0");
        let copy = profile.copy_path();
        std::fs::create_dir_all(copy.parent().expect("上级目录")).expect("建目录");
        std::fs::rename(made, &copy).expect("摆副本");
        assert_eq!(adopt_baseline(&profile), Some(v("2.0.0")));
        assert_eq!(adopt_baseline(&profile), None, "已经有记录了");
        assert_eq!(
            recorded_clone(&profile).map(|cloned| cloned.version),
            Some(v("2.0.0"))
        );
    }

    #[test]
    fn facts_are_read_from_disk() {
        let dir = TestDir::new("audit-observe");
        let profile = profile_in(&dir);
        let made = dir.fake_app("made.app", "2.0.0");
        let copy = profile.copy_path();
        std::fs::create_dir_all(copy.parent().expect("上级目录")).expect("建目录");
        std::fs::rename(made, &copy).expect("摆副本");
        record_clone(&profile, &v("2.0.0")).expect("写记录");

        // 没有状态文件、没有标记：干净。
        let nothing = Sources {
            installer_state: Some(dir.path().join("no-such-file")),
        };
        assert_eq!(check(&profile, &nothing), []);
        assert_eq!(
            check(
                &profile,
                &Sources {
                    installer_state: None
                }
            ),
            []
        );

        // 状态文件指向别人。
        let other = dir.fake_app("Other.app", "2.0.0");
        assert_eq!(check(&profile, &state_for(&dir, &other)), []);

        // 状态文件在我们克隆之后写下，指向我们的副本。
        let record = record_path(&profile);
        let earlier = SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&record)
            .and_then(|file| file.set_modified(earlier))
            .expect("把克隆时刻改早");
        let ours = state_for(&dir, &copy);
        assert_eq!(check(&profile, &ours), [Finding::InstallerTargetsCopy]);

        // 更新标记。
        std::fs::create_dir_all(profile.data_dir()).expect("建数据目录");
        std::fs::write(
            profile.data_dir().join(MARKER),
            r#"{"fromVersion":"2.0.0","toVersion":"3.0.0","ts":1764700000000}"#,
        )
        .expect("写标记");
        let found = check(&profile, &nothing);
        assert_eq!(
            found,
            [Finding::UpdateAttempted(Marker {
                from: Some("2.0.0".to_owned()),
                to: Some("3.0.0".to_owned()),
            })]
        );
        // 标记的内容读不懂也算数。
        std::fs::write(profile.data_dir().join(MARKER), [0xff, 0xfe]).expect("写标记");
        assert_eq!(
            check(&profile, &nothing),
            [Finding::UpdateAttempted(Marker {
                from: None,
                to: None,
            })]
        );
    }

    #[test]
    fn findings_are_written_to_both_logs() {
        let dir = TestDir::new("audit-announce");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        let log = Log::for_profile(&places, "x");
        announce(&places, "x", &[Finding::InstallerTargetsCopy], &log);
        let own = std::fs::read_to_string(log.path()).expect("读日志");
        assert!(
            own.contains("Alert: Auto-update is no longer blocked"),
            "{own}"
        );
        let alerts = std::fs::read_to_string(Log::alerts(&places).path()).expect("读告警记录");
        assert!(
            alerts.contains("x: Auto-update is no longer blocked"),
            "{alerts}"
        );
    }
}
