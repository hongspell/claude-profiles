//! 链接路由的应用包：系统把 `claude://…` 交给它，它再转给正确的那个 Claude。
//!
//! 包里只有界面程序的一份（改名叫 `router`）、一份写着“东西放在哪、管哪个协议”的小文件和一个图标。
//! 平时不运行：系统有链接要递的时候才把它起来，转交完就退出。转交的规则在 `route` 里。
//!
//! Claude 每次启动都会把自己设成 `claude://` 的处理者，所以监护进程在 Claude 起来之后要替路由把它拿回来
//! （见 `attend`）。装和卸都只在用户明说的时候做（`router install` / `router uninstall`）。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::bundle;
use crate::profile::Places;
use crate::tools;
use crate::wrapper::xml_escape;

/// 路由应用包的名字。和各 profile 的包装应用放在同一个目录里。
pub const APP_NAME: &str = "Claude Profiles Router.app";
/// 包里主程序的文件名。界面程序看到自己叫这个名字、又在应用包里，就知道自己是路由。
const PROGRAM: &str = "router";
const CONF: &str = "router.conf";
const ICON: &str = "icon.icns";
/// 测试钩子：包里有这个文件的话，要问人的时候不弹窗，直接按里面写的名字选（写 `cancel` 就是取消）。
#[allow(dead_code)] // 只有界面程序用
pub const TEST_ANSWER: &str = "test-answer";
/// 测试钩子：包里有这个文件的话，只把可执行文件在这个目录下面的 Claude 算作“在运行”。
/// 测试靠它保证链接不会递到这台机器上真的在用的 Claude 那里。
#[allow(dead_code)] // 只有界面程序用
pub const TEST_SCOPE: &str = "test-scope";

pub const DEFAULT_SCHEME: &str = "claude";
/// 换一个协议名。测试用：这样测试不会去碰真的 `claude://` 由谁处理。
pub const ENV_SCHEME: &str = "CLAUDE_PROFILES_SCHEME";

/// 路由应用包里记着的东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conf {
    pub places: Places,
    pub scheme: String,
}

pub fn path(places: &Places) -> PathBuf {
    places.apps.join(APP_NAME)
}

/// 装之前系统把这个协议交给谁，记在这里，卸的时候还回去。
pub fn previous_file(places: &Places) -> PathBuf {
    places.root.join("router").join("previous-handler")
}

/// 协议名只能是字母开头，后面跟字母、数字、`+`、`-`、`.`（RFC 3986）。
pub fn valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && scheme.len() <= 64
}

/// 这次用哪个协议名：环境变量给了就用它，否则是 `claude`。
pub fn scheme_from_env() -> Result<String, String> {
    match std::env::var(ENV_SCHEME) {
        Ok(scheme) if valid_scheme(&scheme) => Ok(scheme.to_ascii_lowercase()),
        Ok(scheme) => Err(format!(
            "The value {scheme:?} of {ENV_SCHEME} is not a valid scheme name"
        )),
        Err(_) => Ok(DEFAULT_SCHEME.to_owned()),
    }
}

/// 这个可执行文件是不是路由应用包的主程序。
#[allow(dead_code)] // 只有界面程序用
pub fn is_router(exe: &Path) -> bool {
    exe.file_name().is_some_and(|name| name == PROGRAM)
        && exe
            .parent()
            .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
}

/// 从路由的主程序路径找到并读出它记着的东西。
pub fn read_conf(program: &Path) -> Result<Conf, String> {
    let conf = program
        .parent()
        .and_then(Path::parent)
        .map(|contents| contents.join("Resources").join(CONF))
        .ok_or_else(|| format!("{} is not inside an app bundle", program.display()))?;
    let text = std::fs::read_to_string(&conf)
        .map_err(|e| format!("Can't read {}: {e}", conf.display()))?;
    parse_conf(&text)
}

/// 装着的路由记着的东西。没装、或者装的是给别的根目录用的，都是 `None`。
pub fn installed(places: &Places) -> Option<Conf> {
    let conf = read_conf(&path(places).join("Contents/MacOS").join(PROGRAM)).ok()?;
    (conf.places.root == places.root).then_some(conf)
}

/// 测试钩子：路由应用包里 `Resources/<名字>` 这个文件的内容。平时没有这些文件。
#[allow(dead_code)] // 只有界面程序用
pub fn test_setting(program: &Path, name: &str) -> Option<String> {
    let file = program.parent()?.parent()?.join("Resources").join(name);
    Some(std::fs::read_to_string(file).ok()?.trim().to_owned())
}

/// 生成（或重新生成）路由应用包：先在旁边建好、签好名，再整个换上去，然后让系统登记它。
pub fn install(places: &Places, scheme: &str) -> Result<PathBuf, String> {
    if !valid_scheme(scheme) {
        return Err(format!("{scheme:?} is not a valid scheme name"));
    }
    let program = tools::ui_program()?;
    let target = path(places);
    let staging = places.apps.join(".router.new.app");
    std::fs::create_dir_all(&places.apps)
        .map_err(|e| format!("Can't create {}: {e}", places.apps.display()))?;
    tools::remove_tree(&staging).map_err(|e| format!("Can't clear {}: {e}", staging.display()))?;
    if let Err(e) = build(&staging, &program, places, scheme) {
        let _ = tools::remove_tree(&staging);
        return Err(e);
    }
    let swapped = tools::remove_tree(&target).and_then(|()| std::fs::rename(&staging, &target));
    if let Err(e) = swapped {
        let _ = tools::remove_tree(&staging);
        return Err(format!("Can't move it to {}: {e}", target.display()));
    }
    tools::register(&target)?;
    Ok(target)
}

/// 删掉路由应用包；本来就没有不算错。
pub fn remove(places: &Places) -> std::io::Result<()> {
    let target = path(places);
    if tools::exists(&target) {
        let _ = tools::unregister(&target);
    }
    tools::remove_tree(&target)
}

fn build(dir: &Path, program: &Path, places: &Places, scheme: &str) -> Result<(), String> {
    let contents = dir.join("Contents");
    let macos = contents.join("MacOS");
    let resources = contents.join("Resources");
    let failed =
        |what: &str, e: std::io::Error| format!("Can't build the router app ({what}): {e}");
    std::fs::create_dir_all(&macos).map_err(|e| failed("creating a folder", e))?;
    std::fs::create_dir_all(&resources).map_err(|e| failed("creating a folder", e))?;
    std::fs::copy(program, macos.join(PROGRAM)).map_err(|e| failed("copying the program", e))?;
    let has_icon = bundle::icon_file(&places.original)
        .is_some_and(|icon| std::fs::copy(icon, resources.join(ICON)).is_ok());
    std::fs::write(resources.join(CONF), conf_text(places, scheme)?)
        .map_err(|e| failed("writing the config", e))?;
    std::fs::write(contents.join("Info.plist"), info_plist(scheme, has_icon))
        .map_err(|e| failed("writing Info.plist", e))?;
    tools::sign_ad_hoc(dir)
}

fn conf_text(places: &Places, scheme: &str) -> Result<String, String> {
    let fields = [
        ("scheme", Some(scheme)),
        ("root", places.root.to_str()),
        ("original", places.original.to_str()),
        ("apps", places.apps.to_str()),
    ];
    let mut text = String::new();
    for (key, value) in fields {
        let value = value.ok_or_else(|| {
            format!("The path of {key} is not valid UTF-8 and can't be written into the router app")
        })?;
        if value.contains('\n') {
            return Err(format!(
                "{key} contains a line break and can't be written into the router app"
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
            .ok_or_else(|| format!("The router app's config is missing {key}"))
    };
    let scheme = get("scheme")?;
    if !valid_scheme(scheme) {
        return Err(format!(
            "The scheme name {scheme:?} recorded in the router app is not valid"
        ));
    }
    Ok(Conf {
        scheme: scheme.to_owned(),
        places: Places::new(
            PathBuf::from(get("root")?),
            PathBuf::from(get("original")?),
            PathBuf::from(get("apps")?),
        ),
    })
}

/// 包标识符。管真协议的那个是固定的；管别的协议的（测试）各有各的，互不相干。
fn bundle_id(scheme: &str) -> String {
    if scheme == DEFAULT_SCHEME {
        "local.claude-profiles.router".to_owned()
    } else {
        format!("local.claude-profiles.router.{}", scheme.replace('+', "-"))
    }
}

fn info_plist(scheme: &str, has_icon: bool) -> String {
    let id = bundle_id(scheme);
    let scheme = xml_escape(scheme);
    let version = env!("CARGO_PKG_VERSION");
    let icon = if has_icon {
        "\t<key>CFBundleIconFile</key>\n\t<string>icon</string>\n"
    } else {
        ""
    };
    // LSUIElement：路由不占 Dock 位置、不出现在 Cmd-Tab 里；它只在要问人的时候弹一个框。
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>zh_CN</string>
	<key>CFBundleDisplayName</key>
	<string>Claude Profiles</string>
	<key>CFBundleExecutable</key>
	<string>{PROGRAM}</string>
{icon}	<key>CFBundleIdentifier</key>
	<string>{id}</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Claude Profiles</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleURLTypes</key>
	<array>
		<dict>
			<key>CFBundleURLName</key>
			<string>Claude link</string>
			<key>CFBundleURLSchemes</key>
			<array>
				<string>{scheme}</string>
			</array>
		</dict>
	</array>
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

    #[test]
    fn scheme_names_follow_the_rules() {
        for good in ["claude", "cp-test.1+x", "A1"] {
            assert!(valid_scheme(good), "{good}");
        }
        for bad in ["", "1abc", "a b", "a/b", "a:b", "协议", &"a".repeat(65)] {
            assert!(!valid_scheme(bad), "{bad}");
        }
    }

    #[test]
    fn conf_round_trips() {
        let places = Places::new(
            "/r oot".into(),
            "/Applications/Claude.app".into(),
            "/a".into(),
        );
        let text = conf_text(&places, "cp-test").expect("写配置");
        assert_eq!(
            parse_conf(&text),
            Ok(Conf {
                places,
                scheme: "cp-test".to_owned()
            })
        );
        assert!(parse_conf("root=/r\noriginal=/o\napps=/a\n").is_err());
        assert!(parse_conf("scheme=a b\nroot=/r\noriginal=/o\napps=/a\n").is_err());
    }

    #[test]
    fn the_router_is_recognised_by_its_place_in_a_bundle() {
        assert!(is_router(Path::new("/a/R.app/Contents/MacOS/router")));
        assert!(!is_router(Path::new("/a/target/release/router")));
        assert!(!is_router(Path::new("/a/R.app/Contents/MacOS/launcher")));
    }

    #[test]
    fn info_plist_declares_the_scheme() {
        let real = info_plist("claude", true);
        assert!(real.contains("<string>claude</string>"));
        assert!(real.contains("<string>local.claude-profiles.router</string>"));
        assert!(real.contains("<key>LSUIElement</key>\n\t<true/>"));
        let test = info_plist("cp-t1", false);
        assert!(test.contains("<string>local.claude-profiles.router.cp-t1</string>"));
        assert!(!test.contains("CFBundleIconFile"));
    }
}
