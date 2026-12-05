//! 管理界面的应用包：`Claude Profiles.app`，和各个 profile 的包装应用放在同一个目录里。
//!
//! 里面有三份程序：主程序 `manager`（界面程序的一份拷贝，靠这个名字认出“我是管理界面”）、
//! 命令行 `claude-profiles`（管理界面要建、删、启动 profile 时就叫它，逻辑只有一份）、
//! 以及命令行生成包装应用时要找的“旁边的界面程序”。APFS 上复制是克隆，不多占磁盘。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::profile::Places;
use crate::tools;

pub const APP_NAME: &str = "Claude Profiles.app";
/// 应用包里主程序的文件名。
const PROGRAM: &str = "manager";
/// 命令行程序的文件名。管理界面找的是“自己旁边的这一份”。
pub const CLI: &str = "claude-profiles";
const CONF: &str = "manager.conf";
const ICON: &str = "icon.icns";
const ICON_BYTES: &[u8] = include_bytes!("../resources/icon.icns");

pub fn path(places: &Places) -> PathBuf {
    places.apps.join(APP_NAME)
}

/// “请管理窗口到前台来，并选中这个 profile”写在哪个文件里：里面就是那个名字。
/// 菜单栏图标写，管理窗口读完就删。
#[allow(dead_code)] // 只有界面程序用
pub fn select_path(places: &Places) -> PathBuf {
    places.root.join("manager.select")
}

/// 这个可执行文件是不是管理界面应用包的主程序。
#[allow(dead_code)] // 只有界面程序用
pub fn is_manager(exe: &Path) -> bool {
    exe.file_name().is_some_and(|name| name == PROGRAM)
        && exe
            .parent()
            .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
}

/// 从主程序路径找到并读出应用包里记着的“东西放在哪”。
#[allow(dead_code)] // 只有界面程序用
pub fn read_conf(program: &Path) -> Result<Places, String> {
    let conf = program
        .parent()
        .and_then(Path::parent)
        .map(|contents| contents.join("Resources").join(CONF))
        .ok_or_else(|| format!("{} is not inside an app bundle", program.display()))?;
    let text = std::fs::read_to_string(&conf)
        .map_err(|e| format!("Can't read {}: {e}", conf.display()))?;
    parse_conf(&text)
}

/// 生成（或重新生成）管理界面的应用包：先在旁边建好、签好名，再整个换上去。
/// 由命令行调，所以“自己”就是要放进去的那份命令行程序。
#[allow(dead_code)] // 只有命令行用
pub fn install(places: &Places) -> Result<PathBuf, String> {
    let cli =
        std::env::current_exe().map_err(|e| format!("Can't find this program's own path: {e}"))?;
    let ui = tools::ui_program()?;
    let target = path(places);
    let staging = places.apps.join(".manager.new.app");
    std::fs::create_dir_all(&places.apps)
        .map_err(|e| format!("Can't create {}: {e}", places.apps.display()))?;
    tools::remove_tree(&staging).map_err(|e| format!("Can't clear {}: {e}", staging.display()))?;
    if let Err(e) = build(&staging, &cli, &ui, places) {
        let _ = tools::remove_tree(&staging);
        return Err(e);
    }
    let swapped = tools::remove_tree(&target).and_then(|()| std::fs::rename(&staging, &target));
    if let Err(e) = swapped {
        let _ = tools::remove_tree(&staging);
        return Err(format!("Can't move it to {}: {e}", target.display()));
    }
    // 登记失败不致命：照样能从 Finder 打开。
    let _ = tools::register(&target);
    Ok(target)
}

/// 删掉管理界面的应用包；本来就没有不算错。
#[allow(dead_code)] // 只有命令行用
pub fn remove(places: &Places) -> std::io::Result<()> {
    let target = path(places);
    if tools::exists(&target) {
        let _ = tools::unregister(&target);
    }
    tools::remove_tree(&target)
}

fn build(dir: &Path, cli: &Path, ui: &Path, places: &Places) -> Result<(), String> {
    let contents = dir.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    let failed = |what: &str, e: std::io::Error| {
        format!("Can't build the Claude Profiles app ({what}): {e}")
    };
    std::fs::create_dir_all(&macos).map_err(|e| failed("creating a folder", e))?;
    std::fs::create_dir_all(&resources).map_err(|e| failed("creating a folder", e))?;
    for (from, name) in [(ui, PROGRAM), (cli, CLI), (ui, tools::UI_PROGRAM)] {
        std::fs::copy(from, macos.join(name)).map_err(|e| failed("copying the program", e))?;
    }
    // 图标是自己的（`resources/icon.icns`，由 `probe render icon` 画出来），编进了程序里。写不上就不带图标。
    let has_icon = std::fs::write(resources.join(ICON), ICON_BYTES).is_ok();
    std::fs::write(resources.join(CONF), conf_text(places)?)
        .map_err(|e| failed("writing the config", e))?;
    std::fs::write(contents.join("Info.plist"), info_plist(has_icon))
        .map_err(|e| failed("writing Info.plist", e))?;
    tools::sign_ad_hoc(dir)
}

fn conf_text(places: &Places) -> Result<String, String> {
    let fields = [
        ("root", places.root.to_str()),
        ("original", places.original.to_str()),
        ("apps", places.apps.to_str()),
    ];
    let mut text = String::new();
    for (key, value) in fields {
        let value = value.ok_or_else(|| format!("The path of {key} is not valid UTF-8 and can't be written into the Claude Profiles app"))?;
        if value.contains('\n') {
            return Err(format!(
                "{key} contains a line break and can't be written into the Claude Profiles app"
            ));
        }
        let _ = writeln!(text, "{key}={value}");
    }
    Ok(text)
}

fn parse_conf(text: &str) -> Result<Places, String> {
    let get = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .ok_or_else(|| format!("The Claude Profiles app's config is missing {key}"))
    };
    Ok(Places::new(
        PathBuf::from(get("root")?),
        PathBuf::from(get("original")?),
        PathBuf::from(get("apps")?),
    ))
}

fn info_plist(has_icon: bool) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let icon = if has_icon {
        "\t<key>CFBundleIconFile</key>\n\t<string>icon</string>\n"
    } else {
        ""
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>{PROGRAM}</string>
	<key>CFBundleIdentifier</key>
	<string>local.claude-profiles.manager</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Claude Profiles</string>
	<key>CFBundleDisplayName</key>
	<string>Claude Profiles</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
{icon}	<key>LSMinimumSystemVersion</key>
	<string>12.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_conf_round_trips() {
        let places = Places::new(
            PathBuf::from("/r/根"),
            PathBuf::from("/Applications/Claude.app"),
            PathBuf::from("/a/Claude Profiles"),
        );
        let text = conf_text(&places).expect("写得出来");
        assert_eq!(parse_conf(&text), Ok(places));
        assert!(parse_conf("root=/r\n").is_err());
    }

    #[test]
    fn only_the_main_program_of_a_bundle_is_the_manager() {
        assert!(is_manager(Path::new(
            "/a/Claude Profiles.app/Contents/MacOS/manager"
        )));
        assert!(!is_manager(Path::new("/a/x.app/Contents/MacOS/launcher")));
        assert!(!is_manager(Path::new("/usr/local/bin/manager")));
    }

    #[test]
    fn the_plist_names_the_main_program() {
        let plist = info_plist(true);
        assert!(plist.contains("<string>manager</string>"));
        assert!(plist.contains("CFBundleIconFile"));
        assert!(!info_plist(false).contains("CFBundleIconFile"));
    }
}
