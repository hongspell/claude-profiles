//! 链接该交给谁：纯规则，不碰系统。
//!
//! - 有 Claude 在跑：只有一个就交给它；不止一个就问人，默认选最近用过的那个（窗口最靠前的）。
//!   在跑的不只是我们的 profile：原版、别的工具起的副本也算，链接本来就可能是给它们的。
//! - 没有 Claude 在跑：只建了一个 profile 就启动它；建了好几个就问启动哪个；一个都没建就交给原版。
//!
//! 链接里常带着登录用的一次性凭据，所以给人看、往日志里写的都是去掉了参数的样子；
//! 也所以“在跑的 Claude”不能只凭可执行文件叫什么来认：别处的 Claude 要先由调用方验过签名（和原版是同一家签的）
//! 才传进来，我们自己的 profile 要既用着它的数据目录、又是从它的副本里跑起来的才算。

use std::path::{Path, PathBuf};

use crate::procs::{ClaudeMain, MAIN_BINARY_SUFFIX};

/// 一条链接最长这么多字节。再长的不转。
pub const MAX_URL_BYTES: usize = 8192;
/// 给人看的链接最多这么多个字。
const SHOWN_CHARS: usize = 96;

/// 一个建好的 profile。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub name: String,
    pub data_dir: PathBuf,
    /// 它的副本（应用包）。
    pub copy: PathBuf,
}

impl Known {
    /// 这个主进程是不是这个 profile 的：用着它的数据目录，并且是从它的副本里跑起来的。
    pub fn owns(&self, main: &ClaudeMain) -> bool {
        main.uses(&self.data_dir) && main.path.starts_with(&self.copy)
    }
}

/// 链接可以交给的一个去处。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dest {
    /// 给人看的名字。同一批去处里不重复。
    pub label: String,
    pub target: Target,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// 我们的一个 profile。`pid` 是它在跑的那个主进程，没在跑就是 `None`（要先启动）。
    Profile { name: String, pid: Option<i32> },
    /// 别的 Claude：原版，或者不归我们管的副本。在跑的才有 `pid`。
    Other {
        bundle: PathBuf,
        data_dir: Option<String>,
        pid: Option<i32>,
    },
}

impl Target {
    pub fn pid(&self) -> Option<i32> {
        match self {
            Target::Profile { pid, .. } | Target::Other { pid, .. } => *pid,
        }
    }
}

/// 拿到一条链接之后怎么办。数字是去处在列表里的下标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    Deliver(usize),
    /// 问人，默认选这一个。
    Ask(usize),
    /// 没有任何去处。
    Nowhere,
}

/// 主进程的可执行文件在哪个应用包里。
pub fn bundle_of(main: &Path) -> Option<PathBuf> {
    let text = main.to_str()?;
    let bundle = text.strip_suffix(MAIN_BINARY_SUFFIX)?.strip_suffix('/')?;
    (!bundle.is_empty()).then(|| PathBuf::from(bundle))
}

/// 现在有哪些去处。有 Claude 在跑就只列在跑的；否则列能启动的。
/// `running` 里不属于任何 profile 的那些，调用方要先验过是可信的。
pub fn destinations(known: &[Known], running: &[ClaudeMain], original: &Path) -> Vec<Dest> {
    let mut dests: Vec<Dest> = Vec::new();
    for main in running {
        let target = match known.iter().find(|profile| profile.owns(main)) {
            Some(profile) => Target::Profile {
                name: profile.name.clone(),
                pid: Some(main.pid),
            },
            None => {
                let Some(bundle) = bundle_of(&main.path) else {
                    continue;
                };
                Target::Other {
                    bundle,
                    data_dir: main.data_dir.clone(),
                    pid: Some(main.pid),
                }
            }
        };
        // 同一个 profile 万一有两个主进程（不该有），只算一个。
        if matches!(&target, Target::Profile { name, .. }
            if dests.iter().any(|dest| matches!(&dest.target, Target::Profile { name: seen, .. } if seen == name)))
        {
            continue;
        }
        let label = label_for(&target, original, &dests);
        dests.push(Dest { label, target });
    }
    if !dests.is_empty() {
        return dests;
    }
    for profile in known {
        dests.push(Dest {
            label: profile.name.clone(),
            target: Target::Profile {
                name: profile.name.clone(),
                pid: None,
            },
        });
    }
    if dests.is_empty() {
        let target = Target::Other {
            bundle: original.to_owned(),
            data_dir: None,
            pid: None,
        };
        let label = label_for(&target, original, &dests);
        dests.push(Dest { label, target });
    }
    dests
}

fn label_for(target: &Target, original: &Path, taken: &[Dest]) -> String {
    let base = match target {
        Target::Profile { name, .. } => name.clone(),
        Target::Other { bundle, .. } if bundle == original => "Claude (original)".to_owned(),
        Target::Other { bundle, .. } => {
            let stem = bundle
                .file_stem()
                .map_or_else(|| "Claude".into(), |stem| stem.to_string_lossy());
            format!("{stem} (another copy)")
        }
    };
    // 名字撞了就加序号：选的时候靠名字认。
    let mut label = base.clone();
    let mut n = 2;
    while taken.iter().any(|dest| dest.label == label) {
        label = format!("{base} {n}");
        n += 1;
    }
    label
}

/// `front_pids`：屏幕上的窗口从前到后各属于哪个进程。用来猜“最近用的是哪个”。
pub fn plan(dests: &[Dest], front_pids: &[i32]) -> Plan {
    match dests {
        [] => Plan::Nowhere,
        [_] => Plan::Deliver(0),
        _ => {
            let front = front_pids.iter().find_map(|pid| {
                dests
                    .iter()
                    .position(|dest| dest.target.pid() == Some(*pid))
            });
            Plan::Ask(front.unwrap_or(0))
        }
    }
}

/// 这条链接能不能转：得是我们管的那个协议，不能太长，不能有控制字符和空白。
pub fn check(url: &str, scheme: &str) -> Result<(), String> {
    if url.len() > MAX_URL_BYTES {
        return Err(format!("it is too long ({} bytes)", url.len()));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("it contains whitespace or control characters".to_owned());
    }
    let (head, _) = url
        .split_once(':')
        .ok_or_else(|| "it is not a link".to_owned())?;
    if !head.eq_ignore_ascii_case(scheme) {
        return Err(format!("it is not a {scheme}:// link"));
    }
    Ok(())
}

/// 给人看、往日志里写的样子：`?` 和 `#` 之后的东西去掉（那里常是凭据），太长的截短。
pub fn redact(url: &str) -> String {
    let cut = url.find(['?', '#']).unwrap_or(url.len());
    let mut shown: String = url[..cut]
        .chars()
        .filter(|c| !c.is_control())
        .take(SHOWN_CHARS)
        .collect();
    if url[..cut].chars().count() > SHOWN_CHARS {
        shown.push('…');
    }
    if cut < url.len() {
        shown.push_str(if url[cut..].starts_with('?') {
            "?…"
        } else {
            "#…"
        });
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGINAL: &str = "/Applications/Claude.app";

    fn known(names: &[&str]) -> Vec<Known> {
        names
            .iter()
            .map(|name| Known {
                name: (*name).to_owned(),
                data_dir: PathBuf::from(format!("/r/profiles/{name}/data")),
                copy: PathBuf::from(format!("/r/Copies.noindex/{name}.app")),
            })
            .collect()
    }

    fn ours(name: &str, pid: i32) -> ClaudeMain {
        ClaudeMain {
            pid,
            path: PathBuf::from(format!(
                "/r/Copies.noindex/{name}.app/Contents/MacOS/Claude"
            )),
            data_dir: Some(format!("/r/profiles/{name}/data")),
        }
    }

    fn other(bundle: &str, data_dir: Option<&str>, pid: i32) -> ClaudeMain {
        ClaudeMain {
            pid,
            path: PathBuf::from(format!("{bundle}/Contents/MacOS/Claude")),
            data_dir: data_dir.map(str::to_owned),
        }
    }

    fn labels(dests: &[Dest]) -> Vec<&str> {
        dests.iter().map(|dest| dest.label.as_str()).collect()
    }

    #[test]
    fn the_only_running_one_gets_the_link() {
        let dests = destinations(&known(&["a", "b"]), &[ours("b", 7)], Path::new(ORIGINAL));
        assert_eq!(labels(&dests), ["b"]);
        assert_eq!(
            dests[0].target,
            Target::Profile {
                name: "b".to_owned(),
                pid: Some(7)
            }
        );
        assert_eq!(plan(&dests, &[]), Plan::Deliver(0));
    }

    #[test]
    fn several_running_means_asking_with_the_frontmost_first() {
        let running = [ours("a", 5), ours("b", 7), other(ORIGINAL, None, 9)];
        let dests = destinations(&known(&["a", "b"]), &running, Path::new(ORIGINAL));
        assert_eq!(labels(&dests), ["a", "b", "Claude (original)"]);
        // 最前面的窗口是别的程序的（pid 1），然后是 b 的。
        assert_eq!(plan(&dests, &[1, 7, 5, 9]), Plan::Ask(1));
        assert_eq!(plan(&dests, &[9, 7]), Plan::Ask(2));
        // 谁都没有窗口在屏幕上：默认第一个。
        assert_eq!(plan(&dests, &[1, 2]), Plan::Ask(0));
    }

    #[test]
    fn copies_from_elsewhere_count_and_are_told_apart() {
        let running = [
            ours("work", 5),
            other("/x/Copies.noindex/work.app", Some("/x/Claude-work"), 6),
            other("/y/work.app", Some("/y/data"), 8),
        ];
        let dests = destinations(&known(&["work"]), &running, Path::new(ORIGINAL));
        assert_eq!(
            labels(&dests),
            ["work", "work (another copy)", "work (another copy) 2"]
        );
        assert_eq!(
            dests[1].target,
            Target::Other {
                bundle: PathBuf::from("/x/Copies.noindex/work.app"),
                data_dir: Some("/x/Claude-work".to_owned()),
                pid: Some(6)
            }
        );
    }

    #[test]
    fn with_nothing_running_a_profile_is_started() {
        let one = destinations(&known(&["a"]), &[], Path::new(ORIGINAL));
        assert_eq!(labels(&one), ["a"]);
        assert_eq!(one[0].target.pid(), None);
        assert_eq!(plan(&one, &[]), Plan::Deliver(0));

        let two = destinations(&known(&["a", "b"]), &[], Path::new(ORIGINAL));
        assert_eq!(labels(&two), ["a", "b"]);
        assert_eq!(plan(&two, &[3]), Plan::Ask(0));

        let none = destinations(&[], &[], Path::new(ORIGINAL));
        assert_eq!(labels(&none), ["Claude (original)"]);
        assert_eq!(plan(&none, &[]), Plan::Deliver(0));
        assert_eq!(plan(&[], &[]), Plan::Nowhere);
    }

    #[test]
    fn using_a_profiles_data_dir_from_another_bundle_does_not_make_it_that_profile() {
        // 别的应用包带着我们的数据目录参数跑：不当成那个 profile（链接是递给应用包的，不能递错地方）。
        let impostor = other("/tmp/X.app", Some("/r/profiles/a/data"), 9);
        let dests = destinations(&known(&["a"]), &[impostor], Path::new(ORIGINAL));
        assert_eq!(labels(&dests), ["X (another copy)"]);
        assert!(!known(&["a"])[0].owns(&other("/tmp/X.app", Some("/r/profiles/a/data"), 9)));
        assert!(known(&["a"])[0].owns(&ours("a", 1)));
    }

    #[test]
    fn a_profile_with_two_main_processes_is_listed_once() {
        let running = [ours("a", 5), ours("a", 6)];
        let dests = destinations(&known(&["a"]), &running, Path::new(ORIGINAL));
        assert_eq!(labels(&dests), ["a"]);
    }

    #[test]
    fn the_bundle_is_found_from_the_main_binary() {
        assert_eq!(
            bundle_of(Path::new("/a b/X.app/Contents/MacOS/Claude")),
            Some(PathBuf::from("/a b/X.app"))
        );
        assert_eq!(bundle_of(Path::new("/a/X.app/Contents/MacOS/Other")), None);
        assert_eq!(bundle_of(Path::new("Contents/MacOS/Claude")), None);
    }

    #[test]
    fn only_links_of_our_scheme_pass() {
        assert_eq!(check("claude://login?code=1", "claude"), Ok(()));
        assert_eq!(check("CLAUDE://x", "claude"), Ok(()));
        assert!(check("https://example.com", "claude").is_err());
        assert!(check("claude", "claude").is_err());
        assert!(check("claude://a b", "claude").is_err());
        assert!(check("claude://a\nb", "claude").is_err());
        assert!(check("-claude://x", "claude").is_err());
        let long = format!("claude://{}", "a".repeat(MAX_URL_BYTES));
        assert!(check(&long, "claude").is_err());
    }

    #[test]
    fn secrets_are_not_shown() {
        assert_eq!(
            redact("claude://login/cb?code=SECRET&x=1"),
            "claude://login/cb?…"
        );
        assert_eq!(redact("claude://x#token=SECRET"), "claude://x#…");
        assert_eq!(redact("claude://plain/path"), "claude://plain/path");
        let long = format!("claude://{}?k=v", "p".repeat(300));
        let shown = redact(&long);
        assert!(shown.ends_with("…?…"));
        assert!(shown.chars().count() < 110);
        assert!(!redact("claude://a?b=SECRET").contains("SECRET"));
    }
}
