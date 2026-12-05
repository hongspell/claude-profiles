//! 建、删、列 profile。
//!
//! 一个 profile “存在”的标志是它的包装应用：建的时候生成，删的时候拿掉。
//! 数据目录是另一回事——删 profile 默认不动数据，以后同名再建可以接回去。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::attend;
use crate::audit;
use crate::bundle::Bundle;
use crate::copy;
use crate::launch::{self, Decision};
use crate::log::Log;
use crate::look::{self, Color, Look};
use crate::policy;
use crate::procs;
use crate::profile::{self, Places, Profile};
use crate::tools;
use crate::wrapper;

/// 建好之后各样东西的情况。
#[derive(Debug)]
pub struct Created {
    pub profile: Profile,
    pub wrapper: PathBuf,
    /// 这个名字之前就建过（这次只是重新生成包装应用、补齐缺的东西）。
    pub existed: bool,
    /// 数据目录里之前就有东西（接回了以前的数据）。
    pub had_data: bool,
    pub copy: Bundle,
    /// 副本没准备好时的说明。
    pub copy_note: Option<String>,
    /// 外观设置。头一次建的时候挑一个别的 profile 还没用的颜色。
    pub look: Look,
}

fn named(places: &Places, name: &str) -> Result<Profile, String> {
    Profile::new(&places.root, name).map_err(|e| format!("The name {name:?} can't be used: {e}"))
}

/// 一个已经建好的 profile。
pub fn existing(places: &Places, name: &str) -> Result<Profile, String> {
    let profile = named(places, name)?;
    if !tools::exists(&wrapper::path(places, &profile)) {
        return Err(format!(
            "There is no profile named {name} (create it with profile create {name})"
        ));
    }
    Ok(profile)
}

/// 建一个 profile；已经有同名的就补齐缺的东西并重新生成包装应用，数据不动。
pub fn create(places: &Places, name: &str) -> Result<Created, String> {
    named(places, name)?;
    tools::private_dir(&places.root)
        .map_err(|e| format!("Can't create {}: {e}", places.root.display()))?;
    std::fs::create_dir_all(&places.apps)
        .map_err(|e| format!("Can't create {}: {e}", places.apps.display()))?;
    // 目录现在都在了，换成真实路径再往下用（要写进包装应用，也要和系统报的路径比较）。
    let places = places.resettled();
    let profile = named(&places, name)?;
    let existed = tools::exists(&wrapper::path(&places, &profile));

    tools::private_dir(&profile.dir())
        .map_err(|e| format!("Can't create {}: {e}", profile.dir().display()))?;
    let _lock = match tools::try_lock(&profile.lock_path()) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            return Err(format!(
                "{name} is starting or running; quit it first, then try again"
            ));
        }
        Err(e) => return Err(format!("Can't take the lock of {name}: {e}")),
    };

    policy::ensure(&profile.policy_dir())
        .map_err(|e| format!("Can't write the policy that blocks auto-update: {e}"))?;
    let had_data = has_entries(&profile.data_dir());
    tools::private_dir(&profile.data_dir())
        .map_err(|e| format!("Can't create {}: {e}", profile.data_dir().display()))?;
    let copy_note = prepare_copy(&places, &profile);
    let wrapper = wrapper::create(&places, &profile)?;
    let look = settle_look(&places, &profile);
    Ok(Created {
        copy: Bundle::read(&profile.copy_path()),
        profile,
        wrapper,
        existed,
        had_data,
        copy_note,
        look,
    })
}

/// 这个 profile 的外观设置。已经有设置文件就原样用；没有就挑一个别的 profile 没用的颜色存下来。
/// 存不下来不算建 profile 失败：界面那边没有文件时会按名字定一个颜色。
fn settle_look(places: &Places, profile: &Profile) -> Look {
    if look::exists(profile) {
        return look::load(profile);
    }
    let taken: Vec<Color> = names(places)
        .iter()
        .filter(|name| name.as_str() != profile.name())
        .filter_map(|name| Profile::new(&places.root, name).ok())
        .filter(look::exists)
        .map(|other| look::load(&other).color)
        .collect();
    let fresh = Look::with_color(look::pick_color(&taken));
    let _ = look::save(profile, &fresh);
    fresh
}

/// 按和启动时同一套规则准备副本。副本准备不好不算建 profile 失败：启动时还会再按规则来一遍。
fn prepare_copy(places: &Places, profile: &Profile) -> Option<String> {
    let seen = launch::observe(profile, &places.original);
    match launch::decide(&seen) {
        Decision::Launch => {
            // 很早的版本建的 profile 没有克隆记录：把现在的版本当作基准。
            audit::adopt_baseline(profile);
            None
        }
        Decision::CloneThenLaunch => {
            match copy::refresh(
                &places.original,
                &profile.copy_path(),
                &tools::verify_signature,
            ) {
                // 记不下来不算失败：只是事后检查少一个依据，下次启动会补记。
                Ok(version) => audit::record_clone(profile, &version).err().map(|e| {
                    format!("The copy was cloned, but its version could not be recorded: {e}")
                }),
                Err(e) => Some(format!(
                    "Cloning failed this time ({e}); it will be tried again at launch"
                )),
            }
        }
        Decision::Activate(pid) => Some(format!(
            "It is running (pid {pid}); the copy was left alone"
        )),
        Decision::Refuse(why) => Some(format!(
            "{why}; the copy will be cloned at launch once the original is usable"
        )),
    }
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// 删掉之后的情况。
#[derive(Debug)]
pub struct Deleted {
    /// 留下来的数据在哪；`None` 表示没有数据留下。
    pub data_kept: Option<PathBuf>,
}

/// 删一个 profile：包装应用和副本。`with_data` 为真时连数据目录、关闭自更新的配置和日志一起删。
/// 正在启动或运行的不删。
pub fn delete(places: &Places, name: &str, with_data: bool) -> Result<Deleted, String> {
    let profile = named(places, name)?;
    let wrapper = wrapper::path(places, &profile);
    let copy = profile.copy_path();
    let dir = profile.dir();
    if ![&wrapper, &copy, &dir]
        .into_iter()
        .any(|path| tools::exists(path))
    {
        return Err(format!("There is no profile named {name}"));
    }

    let lock = if tools::exists(&dir) {
        match tools::try_lock(&profile.lock_path()) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => {
                return Err(format!(
                    "{name} is starting or running; quit it first, then delete it"
                ));
            }
            Err(e) => return Err(format!("Can't take the lock of {name}: {e}")),
        }
    } else {
        None
    };
    if let Some(pid) = procs::running_with_data_dir(&profile.data_dir()) {
        return Err(format!(
            "{name} is running (pid {pid}); quit it first, then delete it"
        ));
    }
    if let Some(pid) = procs::running_from(&copy) {
        return Err(format!(
            "A process (pid {pid}) is still running from the copy of {name}; end it first, then delete"
        ));
    }

    wrapper::remove(places, &profile)
        .map_err(|e| format!("Can't delete {}: {e}", wrapper.display()))?;
    copy::remove(&copy).map_err(|e| format!("Can't delete {}: {e}", copy.display()))?;
    // 副本没了，“它是我们克隆的哪个版本”的记录也跟着作废。
    audit::forget_clone(&profile).map_err(|e| format!("Can't delete the clone record: {e}"))?;
    // 界面进程用的那份程序是每次启动时现复制的，留着没有用。本来就没有不算错。
    let ui_program = attend::ui_program_path(places, &profile);
    match std::fs::remove_file(&ui_program) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("Can't delete {}: {e}", ui_program.display()));
        }
        _ => {}
    }
    if !with_data {
        let data_dir = profile.data_dir();
        return Ok(Deleted {
            data_kept: has_entries(&data_dir).then_some(data_dir),
        });
    }
    drop(lock);
    tools::remove_tree(&dir).map_err(|e| format!("Can't delete {}: {e}", dir.display()))?;
    let log = Log::for_profile(places, name);
    match std::fs::remove_file(log.path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("Can't delete {}: {e}", log.path().display()))
        }
        _ => Ok(Deleted { data_kept: None }),
    }
}

/// `list` 里的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    /// 有包装应用，也就是这个 profile 是建好的。
    pub wrapper: bool,
    pub copy: Bundle,
    pub has_data: bool,
    pub running: Option<i32>,
}

/// 所有建好的 profile 的名字（有包装应用的），按名字排序。
pub fn names(places: &Places) -> Vec<String> {
    wrapper::names(places)
}

/// 所有建好的 profile，加上只剩数据或只剩副本的名字。按名字排序。
pub fn list(places: &Places) -> Vec<Listed> {
    let mut names: BTreeSet<String> = names(places).into_iter().collect();
    for dir in entries(&places.root.join("profiles")) {
        names.extend(file_name(&dir));
    }
    for copy in entries(&places.root.join("Copies.noindex")) {
        if copy.extension().is_some_and(|ext| ext == "app") {
            names.extend(
                copy.file_stem()
                    .and_then(|stem| stem.to_str())
                    .map(str::to_owned),
            );
        }
    }
    names
        .into_iter()
        .filter_map(|name| {
            let profile = Profile::new(&places.root, &name).ok()?;
            Some(Listed {
                wrapper: tools::exists(&wrapper::path(places, &profile)),
                copy: Bundle::read(&profile.copy_path()),
                has_data: has_entries(&profile.data_dir()),
                running: procs::running_with_data_dir(&profile.data_dir()),
                name,
            })
        })
        .collect()
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default()
}

fn file_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    // 名字不合法的（比如克隆中途留下的隐藏目录）不是 profile。
    profile::validate_name(name).ok().map(|()| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::Version;
    use crate::testdir::TestDir;

    fn places(dir: &TestDir) -> Places {
        Places::new(
            dir.path().join("root"),
            dir.fake_app("Original.app", "2.0.0"),
            dir.path().join("apps"),
        )
    }

    fn present(text: &str) -> Bundle {
        Bundle::Present(Version::parse(text).expect("测试里的版本号写错了"))
    }

    /// 假原版没有签名，过不了正式的签名检查，所以这里直接摆一个副本，看建 profile 的其余部分。
    fn with_copy(dir: &TestDir, places: &Places, name: &str, version: &str) {
        let made = dir.fake_app(&format!("staged-{name}.app"), version);
        let copy = Profile::new(&places.root, name)
            .expect("名字合法")
            .copy_path();
        std::fs::create_dir_all(copy.parent().expect("副本有上级目录")).expect("建目录");
        std::fs::rename(made, copy).expect("摆副本");
    }

    #[test]
    fn a_created_profile_has_everything_in_place() {
        let dir = TestDir::new("manage-create");
        let places = places(&dir);
        with_copy(&dir, &places, "工作1", "2.0.0");
        let created = create(&places, "工作1").expect("建 profile");
        assert!(!created.existed);
        assert!(!created.had_data);
        assert_eq!(created.copy, present("2.0.0"));
        assert_eq!(created.copy_note, None);

        let profile = existing(&places, "工作1").expect("建好了就该找得到");
        assert_eq!(profile, created.profile);
        assert!(profile.data_dir().is_dir());
        assert!(profile.policy_dir().join("_meta.json").is_file());
        assert_eq!(
            wrapper::conf_of(&created.wrapper)
                .expect("读包装应用的配置")
                .name,
            "工作1"
        );
        tools::verify_signature(&created.wrapper).expect("包装应用的签名应该完整");
    }

    #[test]
    fn data_and_profile_dirs_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new("manage-private");
        let places = places(&dir);
        with_copy(&dir, &places, "x", "2.0.0");
        let created = create(&places, "x").expect("建 profile");
        for path in [created.profile.dir(), created.profile.data_dir()] {
            let mode = path.metadata().expect("读权限").permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{}", path.display());
        }
    }

    #[test]
    fn creating_again_keeps_the_data() {
        let dir = TestDir::new("manage-recreate");
        let places = places(&dir);
        with_copy(&dir, &places, "x", "2.0.0");
        let first = create(&places, "x").expect("建 profile");
        let kept = first.profile.data_dir().join("config.json");
        std::fs::write(&kept, "登录状态").expect("写数据");

        let second = create(&places, "x").expect("再建一次");
        assert!(second.existed);
        assert!(second.had_data);
        assert_eq!(std::fs::read_to_string(&kept).expect("读数据"), "登录状态");
    }

    #[test]
    fn an_unusable_original_is_reported_but_does_not_block_creation() {
        let dir = TestDir::new("manage-no-original");
        let places = Places::new(
            dir.path().join("root"),
            dir.path().join("Missing.app"),
            dir.path().join("apps"),
        );
        let created = create(&places, "x").expect("没有原版也能先把 profile 建出来");
        assert_eq!(created.copy, Bundle::Missing);
        assert!(created.copy_note.is_some());
    }

    #[test]
    fn deleting_keeps_the_data_unless_told_otherwise() {
        let dir = TestDir::new("manage-delete");
        let places = places(&dir);
        with_copy(&dir, &places, "x", "2.0.0");
        let created = create(&places, "x").expect("建 profile");
        let data = created.profile.data_dir();
        std::fs::write(data.join("config.json"), "登录状态").expect("写数据");
        Log::for_profile(&places, "x").line("一行日志");

        let deleted = delete(&places, "x", false).expect("删 profile");
        assert_eq!(deleted.data_kept.as_deref(), Some(data.as_path()));
        assert!(existing(&places, "x").is_err());
        assert!(!tools::exists(&created.wrapper));
        assert!(!tools::exists(&created.profile.copy_path()));
        assert!(data.join("config.json").is_file());
        // 只剩数据的名字还列得出来，但不算建好的 profile。
        assert_eq!(
            list(&places),
            [Listed {
                name: "x".to_owned(),
                wrapper: false,
                copy: Bundle::Missing,
                has_data: true,
                running: None,
            }]
        );

        let purged = delete(&places, "x", true).expect("连数据一起删");
        assert_eq!(purged.data_kept, None);
        assert!(!tools::exists(&created.profile.dir()));
        assert!(!tools::exists(Log::for_profile(&places, "x").path()));
        assert!(list(&places).is_empty());
        assert!(
            delete(&places, "x", true).is_err(),
            "已经没有了，再删应该报错"
        );
    }

    #[test]
    fn a_profile_that_is_starting_is_not_touched() {
        let dir = TestDir::new("manage-locked");
        let places = places(&dir);
        with_copy(&dir, &places, "x", "2.0.0");
        let created = create(&places, "x").expect("建 profile");
        // 监护进程启动期间和 Claude 运行期间都拿着这把锁。
        let held = tools::try_lock(&created.profile.lock_path())
            .expect("拿锁出错")
            .expect("应该拿得到");
        assert!(delete(&places, "x", true).is_err());
        assert!(create(&places, "x").is_err());
        assert!(tools::exists(&created.wrapper));
        drop(held);
        delete(&places, "x", true).expect("放开锁之后可以删");
    }

    #[test]
    fn profiles_are_listed_by_name() {
        let dir = TestDir::new("manage-list");
        let places = places(&dir);
        for name in ["工作1", "a", "个人2"] {
            with_copy(&dir, &places, name, "2.0.0");
            create(&places, name).expect("建 profile");
        }
        let names: Vec<String> = list(&places).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["a", "个人2", "工作1"]);
        assert!(list(&places).iter().all(|p| p.wrapper && !p.has_data));
    }

    #[test]
    fn bad_names_are_refused_everywhere() {
        let dir = TestDir::new("manage-names");
        let places = places(&dir);
        assert!(create(&places, "a/b").is_err());
        assert!(delete(&places, "..", true).is_err());
        assert!(existing(&places, "Claude").is_err());
        assert!(!tools::exists(&places.root), "名字不合法时什么都不该建");
    }
}
