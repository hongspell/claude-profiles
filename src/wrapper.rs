//! 包装应用：每个 profile 一个，用户放进 Dock 的就是它。
//!
//! 里面只有我们自己的程序、一份写着“我是哪个 profile、东西放在哪”的小文件和一个图标。
//! 它被点开后只做一件事：另起一个监护进程，然后马上退出。这样每次点 Dock 图标都是一次全新的启动，
//! “已经在运行就只激活”由监护进程来判断，不依赖系统对“这个应用已在运行”的处理。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::bundle;
use crate::profile::{Places, Profile};
use crate::tools;

/// 包装应用里主程序的文件名。
const LAUNCHER: &str = "launcher";
const CONF: &str = "profile.conf";
const ICON: &str = "icon.icns";

/// 包装应用里记着的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conf {
    pub name: String,
    pub places: Places,
}

pub fn path(places: &Places, profile: &Profile) -> PathBuf {
    places.wrapper_path(profile.name())
}

/// 所有建好的 profile 的名字（有包装应用的），按名字排序。
pub fn names(places: &Places) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    let bundles = std::fs::read_dir(&places.apps)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_else(|_| Vec::new());
    // 只认记着同一个根目录的包装应用，免得把别处的同类东西算进来。
    for bundle in bundles {
        if let Ok(conf) = conf_of(&bundle)
            && conf.places.root == places.root
        {
            names.insert(conf.name);
        }
    }
    names.into_iter().collect()
}

/// 生成（或重新生成）一个 profile 的包装应用：先在旁边建好、签好名，再整个换上去。
pub fn create(places: &Places, profile: &Profile) -> Result<PathBuf, String> {
    let launcher =
        std::env::current_exe().map_err(|e| format!("Can't find this program's own path: {e}"))?;
    let target = path(places, profile);
    let staging = places.apps.join(format!(".{}.new.app", profile.name()));
    std::fs::create_dir_all(&places.apps)
        .map_err(|e| format!("Can't create {}: {e}", places.apps.display()))?;
    tools::remove_tree(&staging).map_err(|e| format!("Can't clear {}: {e}", staging.display()))?;
    if let Err(e) = build(&staging, &launcher, places, profile) {
        let _ = tools::remove_tree(&staging);
        return Err(e);
    }
    let swapped = tools::remove_tree(&target).and_then(|()| std::fs::rename(&staging, &target));
    if let Err(e) = swapped {
        let _ = tools::remove_tree(&staging);
        return Err(format!("Can't move it to {}: {e}", target.display()));
    }
    // 登记失败不致命：照样能从 Finder 和 Dock 打开，只是系统可能晚一点才认识它。
    let _ = tools::register(&target);
    Ok(target)
}

/// 删掉一个 profile 的包装应用；本来就没有不算错。
pub fn remove(places: &Places, profile: &Profile) -> std::io::Result<()> {
    let target = path(places, profile);
    if tools::exists(&target) {
        let _ = tools::unregister(&target);
    }
    tools::remove_tree(&target)
}

fn build(dir: &Path, launcher: &Path, places: &Places, profile: &Profile) -> Result<(), String> {
    let contents = dir.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    let failed =
        |what: &str, e: std::io::Error| format!("Can't build the wrapper app ({what}): {e}");
    std::fs::create_dir_all(&macos).map_err(|e| failed("creating a folder", e))?;
    std::fs::create_dir_all(&resources).map_err(|e| failed("creating a folder", e))?;
    // 把我们自己复制进去。APFS 上是克隆，不多占磁盘。
    std::fs::copy(launcher, macos.join(LAUNCHER))
        .map_err(|e| failed("copying the main program", e))?;
    // 界面程序跟着放进来：启动没成时弹提示框、监护进程起界面进程，找的都是“旁边的那一份”。
    // 找不到它不拦着建包装应用，只是没有界面；`profile create` 会说出来。
    let ui = launcher.with_file_name(tools::UI_PROGRAM);
    if ui.is_file() {
        std::fs::copy(&ui, macos.join(tools::UI_PROGRAM))
            .map_err(|e| failed("copying the UI program", e))?;
    }
    // 借用原版的图标，这样 Dock 里的包装应用和运行中的副本长得一样。借不到就用系统默认图标。
    let has_icon = bundle::icon_file(&places.original)
        .is_some_and(|icon| std::fs::copy(icon, resources.join(ICON)).is_ok());
    std::fs::write(resources.join(CONF), conf_text(places, profile.name())?)
        .map_err(|e| failed("writing the config", e))?;
    std::fs::write(
        contents.join("Info.plist"),
        info_plist(profile.name(), has_icon),
    )
    .map_err(|e| failed("writing Info.plist", e))?;
    tools::sign_ad_hoc(dir)
}

/// 这个可执行文件是不是某个包装应用的主程序。
pub fn is_launcher(exe: &Path) -> bool {
    exe.file_name().is_some_and(|name| name == LAUNCHER)
        && exe
            .parent()
            .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
}

/// 读出某个包装应用记着的东西。
pub fn conf_of(bundle: &Path) -> Result<Conf, String> {
    read_conf(&bundle.join("Contents/MacOS").join(LAUNCHER))
}

/// 从包装应用的主程序路径找到并读出它记着的东西。
pub fn read_conf(launcher: &Path) -> Result<Conf, String> {
    let conf = launcher
        .parent()
        .and_then(Path::parent)
        .map(|contents| contents.join("Resources").join(CONF))
        .ok_or_else(|| format!("{} is not inside an app bundle", launcher.display()))?;
    let text = std::fs::read_to_string(&conf)
        .map_err(|e| format!("Can't read {}: {e}", conf.display()))?;
    parse_conf(&text)
}

fn conf_text(places: &Places, name: &str) -> Result<String, String> {
    let fields = [
        ("name", Some(name)),
        ("root", places.root.to_str()),
        ("original", places.original.to_str()),
        ("apps", places.apps.to_str()),
    ];
    let mut text = String::new();
    for (key, value) in fields {
        let value = value.ok_or_else(|| {
            format!(
                "The path of {key} is not valid UTF-8 and can't be written into the wrapper app"
            )
        })?;
        if value.contains('\n') {
            return Err(format!(
                "{key} contains a line break and can't be written into the wrapper app"
            ));
        }
        let _ = writeln!(text, "{key}={value}");
    }
    Ok(text)
}

fn parse_conf(text: &str) -> Result<Conf, String> {
    let get = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .ok_or_else(|| format!("The wrapper app's config is missing {key}"))
    };
    Ok(Conf {
        name: get("name")?.to_owned(),
        places: Places::new(
            PathBuf::from(get("root")?),
            PathBuf::from(get("original")?),
            PathBuf::from(get("apps")?),
        ),
    })
}

/// 包标识符只能用 ASCII 字母、数字、点和连字符，而名字可以是中文，所以用名字的散列（FNV-1a）。
fn bundle_id(name: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("local.claude-profiles.profile.{hash:016x}")
}

/// 把文本写进 plist（XML）之前要做的转义。
pub fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn info_plist(name: &str, has_icon: bool) -> String {
    let id = bundle_id(name);
    let name = xml_escape(name);
    let version = env!("CARGO_PKG_VERSION");
    let icon = if has_icon {
        "\t<key>CFBundleIconFile</key>\n\t<string>icon</string>\n"
    } else {
        ""
    };
    // LSUIElement：包装应用自己不占 Dock 位置、不出现在 Cmd-Tab 里，出现的是它启动的那个副本。
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>zh_CN</string>
	<key>CFBundleDisplayName</key>
	<string>{name}</string>
	<key>CFBundleExecutable</key>
	<string>{LAUNCHER}</string>
{icon}	<key>CFBundleIdentifier</key>
	<string>{id}</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>{name}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
	<key>LSMinimumSystemVersion</key>
	<string>12.0</string>
	<key>LSUIElement</key>
	<true/>
</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::{Bundle, Version};
    use crate::testdir::TestDir;

    fn places(root: &Path) -> Places {
        Places::new(
            root.join("root"),
            root.join("Original.app"),
            root.join("apps"),
        )
    }

    #[test]
    fn conf_round_trips() {
        let places = places(Path::new("/nonexistent/with space"));
        let text = conf_text(&places, "工作1").expect("生成配置");
        assert_eq!(
            parse_conf(&text),
            Ok(Conf {
                name: "工作1".to_owned(),
                places
            })
        );
    }

    #[test]
    fn incomplete_conf_is_rejected() {
        let error = parse_conf("name=x\nroot=/r\n").expect_err("缺了字段应该失败");
        assert!(error.contains("original"), "{error}");
        // 键名必须完全一致，前缀相同不算。
        assert!(parse_conf("names=x\nroot=/r\noriginal=/o\napps=/a\n").is_err());
    }

    #[test]
    fn bundle_id_is_stable_ascii_and_distinct() {
        let a = bundle_id("工作1");
        assert_eq!(a, bundle_id("工作1"));
        assert_ne!(a, bundle_id("工作2"));
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        );
    }

    #[test]
    fn info_plist_escapes_the_name_and_marks_the_icon() {
        let with_icon = info_plist("R&D <1>", true);
        assert!(with_icon.contains("<string>R&amp;D &lt;1&gt;</string>"));
        assert!(with_icon.contains("<key>CFBundleIconFile</key>"));
        assert!(with_icon.contains("<key>LSUIElement</key>\n\t<true/>"));
        assert!(with_icon.contains("<string>launcher</string>"));
        assert!(!info_plist("x", false).contains("CFBundleIconFile"));
    }

    #[test]
    fn launcher_is_recognised_by_its_place_in_a_bundle() {
        assert!(is_launcher(Path::new(
            "/a/工作1.app/Contents/MacOS/launcher"
        )));
        assert!(!is_launcher(Path::new("/a/target/release/launcher")));
        assert!(!is_launcher(Path::new(
            "/a/x.app/Contents/MacOS/claude-profiles"
        )));
    }

    #[test]
    fn a_built_wrapper_is_signed_and_knows_its_profile() {
        let dir = TestDir::new("wrapper-build");
        let places = places(dir.path());
        let profile = Profile::new(&places.root, "工作1").expect("名字合法");
        let app = dir.path().join("工作1.app");
        let me = std::env::current_exe().expect("取不到自己的路径");
        build(&app, &me, &places, &profile).expect("生成包装应用");

        tools::verify_signature(&app).expect("签名应该完整");
        let version = Version::parse(env!("CARGO_PKG_VERSION")).expect("包版本号");
        assert_eq!(Bundle::read(&app), Bundle::Present(version));
        let launcher = app.join("Contents/MacOS").join(LAUNCHER);
        assert!(is_launcher(&launcher));
        let conf = read_conf(&launcher).expect("读配置");
        assert_eq!(conf.name, "工作1");
        assert_eq!(conf.places, places);
    }
}
