//! 把后台助手装成当前用户的 launchd 任务：登录时启动，意外退出时由 launchd 重新拉起。
//!
//! 不用 sudo，也不装到系统目录：任务文件放在 `~/Library/LaunchAgents/`，装载到这个用户的图形会话里。
//! 任务跑的不是编译目录里那份程序，而是安装时复制到 `<root>/bin/` 的一份——编译目录会被重新编译、
//! 清理甚至删掉。所以重新编译之后要重装一次（包装应用也是这样）。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::audit;
use crate::ffi;
use crate::guard;
use crate::helper;
use crate::log::Log;
use crate::profile::{self, Places};
use crate::tools;
use crate::wrapper;

pub const ENV_LABEL: &str = "CLAUDE_PROFILES_AGENT_LABEL";
pub const ENV_AGENTS_DIR: &str = "CLAUDE_PROFILES_AGENTS_DIR";

const DEFAULT_LABEL: &str = "local.claude-profiles.helper";
const DEFAULT_AGENTS_DIR: &str = "Library/LaunchAgents";
const PROGRAM: &str = "claude-profiles";

/// 安装时原样带进任务环境的设置。都是给测试用的，平时一个都没设。
const PASSED_ON: [&str; 5] = [
    helper::ENV_LIFETIME_SECS,
    helper::ENV_AUDIT_SECS,
    audit::ENV_INSTALLER_STATE,
    guard::ENV_CONFIRM_SECS,
    guard::ENV_DEFAULT_DATA,
];

/// 卸载之后等 launchd 真的把任务拿掉，最多等这么久。
const UNLOAD_LIMIT: Duration = Duration::from_secs(10);
/// 装载之后等助手起来，最多等这么久。
const START_LIMIT: Duration = Duration::from_secs(5);
const LOAD_TRIES: u32 = 3;
const LOAD_PAUSE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(100);

/// 后台助手的 launchd 任务：叫什么、任务文件在哪、跑哪份程序。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub label: String,
    pub plist: PathBuf,
    pub program: PathBuf,
}

impl Agent {
    /// 默认叫 `local.claude-profiles.helper`，任务文件在 `~/Library/LaunchAgents/`。
    /// 测试时用环境变量换一个标签和目录，不碰真的那个。
    pub fn from_env(places: &Places) -> Result<Self, String> {
        let label = match std::env::var_os(ENV_LABEL).filter(|label| !label.is_empty()) {
            None => DEFAULT_LABEL.to_owned(),
            Some(label) => label
                .into_string()
                .map_err(|_| format!("The environment variable {ENV_LABEL} is not valid UTF-8"))?,
        };
        let dir = match profile::env_path(ENV_AGENTS_DIR)? {
            Some(dir) => dir,
            None => profile::env_path("HOME")?
                .map(|home| home.join(DEFAULT_AGENTS_DIR))
                .ok_or_else(|| {
                    "HOME is not set, so there is nowhere to put the job file".to_owned()
                })?,
        };
        Self::new(places, &label, &dir)
    }

    fn new(places: &Places, label: &str, dir: &Path) -> Result<Self, String> {
        // 标签要当文件名用，也要原样交给 launchctl。
        let plain = !label.is_empty()
            && !label.starts_with('.')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
        if !plain {
            return Err(format!(
                "The job label {label:?} can't be used: only letters, digits, dots, hyphens and underscores, and no leading dot"
            ));
        }
        Ok(Self {
            label: label.to_owned(),
            plist: dir.join(format!("{label}.plist")),
            program: places.root.join("bin").join(PROGRAM),
        })
    }

    /// launchd 里“当前用户的图形会话”这个域。
    fn domain() -> String {
        format!("gui/{}", ffi::user_id())
    }

    fn target(&self) -> String {
        format!("{}/{}", Self::domain(), self.label)
    }

    /// 任务文件的内容。`extra` 是额外带进任务环境的设置。
    fn plist_text(&self, places: &Places, extra: &[(&str, String)]) -> Result<String, String> {
        let path = |what: &str, path: &Path| {
            path.to_str().map(wrapper::xml_escape).ok_or_else(|| {
                format!(
                    "The path of {what} is not valid UTF-8 and can't be written to the job file"
                )
            })
        };
        let label = wrapper::xml_escape(&self.label);
        let program = path("the program", &self.program)?;
        let log = path("the log", Log::helper(places).path())?;
        // 位置明着写进去：launchd 启动的进程没有我们终端里的环境变量，助手和它另起的监护进程要看到同一组位置。
        let mut environment = String::new();
        let places = [
            (profile::ENV_ROOT, path("the root folder", &places.root)?),
            (
                profile::ENV_ORIGINAL,
                path("the original", &places.original)?,
            ),
            (
                profile::ENV_APPS,
                path("the wrapper app folder", &places.apps)?,
            ),
        ];
        let extra = extra
            .iter()
            .map(|(key, value)| (*key, wrapper::xml_escape(value)));
        for (key, value) in places.into_iter().chain(extra) {
            let _ = writeln!(
                environment,
                "\t\t<key>{key}</key>\n\t\t<string>{value}</string>"
            );
        }
        // RunAtLoad：装载时（也就是每次登录时）启动。
        // KeepAlive/SuccessfulExit=false：异常退出（崩溃、被杀）才重新拉起；它自己正常退出（已经有一个在跑）就不拉。
        // ProcessType=Interactive、LegacyTimers：launchd 对没写 ProcessType 的任务默认要限速，
        // 还会把它的定时器和别人的合并着触发。实测那样的话，
        // 助手动手之前那 20 ms 的“再看一眼”会被拖到 150 ms 上下，没带参数的 Claude 就多活这么久。
        // 这两项让它和普通应用一个待遇、定时器准时。它平时一直睡在 kevent 里，本来就不占资源。
        Ok(format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program}</string>
		<string>helper</string>
		<string>run</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
{environment}	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<dict>
		<key>SuccessfulExit</key>
		<false/>
	</dict>
	<key>ProcessType</key>
	<string>Interactive</string>
	<key>LegacyTimers</key>
	<true/>
	<key>StandardOutPath</key>
	<string>{log}</string>
	<key>StandardErrorPath</key>
	<string>{log}</string>
</dict>
</plist>
"#
        ))
    }

    /// 把程序和任务文件放到位。都是先写到旁边再改名换上：
    /// 正在跑的旧助手用的还是原来那份文件，不会被改到一半的程序害死；任务文件也不会只写了半个。
    fn stage(&self, places: &Places, extra: &[(&str, String)]) -> Result<(), String> {
        let text = self.plist_text(places, extra)?;
        let me = std::env::current_exe()
            .map_err(|e| format!("Can't find this program's own path: {e}"))?;
        let bin = parent_of(&self.program)?;
        tools::private_dir(bin).map_err(|e| format!("Can't create {}: {e}", bin.display()))?;
        let staged = bin.join(format!(".{PROGRAM}.new"));
        std::fs::copy(&me, &staged)
            .and_then(|_| std::fs::rename(&staged, &self.program))
            .map_err(|e| {
                let _ = std::fs::remove_file(&staged);
                format!("Can't put the program at {}: {e}", self.program.display())
            })?;
        // 界面程序跟着放过去：助手重开副本时起的监护进程，要在自己旁边找到它。
        if let Ok(ui) = tools::ui_program() {
            let target = bin.join(tools::UI_PROGRAM);
            let staged = bin.join(format!(".{}.new", tools::UI_PROGRAM));
            std::fs::copy(&ui, &staged)
                .and_then(|_| std::fs::rename(&staged, &target))
                .map_err(|e| {
                    let _ = std::fs::remove_file(&staged);
                    format!("Can't put the UI program at {}: {e}", target.display())
                })?;
        }

        let dir = parent_of(&self.plist)?;
        std::fs::create_dir_all(dir).map_err(|e| format!("Can't create {}: {e}", dir.display()))?;
        let staged = dir.join(format!(".{}.new", self.label));
        std::fs::write(&staged, text)
            .and_then(|()| std::fs::rename(&staged, &self.plist))
            .map_err(|e| {
                let _ = std::fs::remove_file(&staged);
                format!("Can't write the job file {}: {e}", self.plist.display())
            })
    }

    /// 拿掉任务文件和程序。本来就没有不算错。
    fn unstage(&self) -> Result<(), String> {
        let ui = self.program.with_file_name(tools::UI_PROGRAM);
        for path in [&self.plist, &self.program, &ui] {
            match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(format!("Can't delete {}: {e}", path.display()));
                }
                _ => {}
            }
        }
        // 放程序的目录空了就一起拿掉；里面还有别的东西就留着。
        if let Ok(bin) = parent_of(&self.program) {
            let _ = std::fs::remove_dir(bin);
        }
        Ok(())
    }

    /// 从 launchd 里卸掉，并等它真的没了。没装载着就什么都不做。
    fn unload(&self) -> Result<(), String> {
        let target = self.target();
        if !tools::launchd_loaded(&target) {
            return Ok(());
        }
        // 卸载会请助手退出；它没有要收尾的东西，马上就走。成没成看下面还在不在，不看这条命令的返回。
        let said = tools::launchd_bootout(&target);
        let begun = Instant::now();
        while tools::launchd_loaded(&target) {
            if begun.elapsed() >= UNLOAD_LIMIT {
                return Err(format!(
                    "Can't unload {} from launchd{}",
                    self.label,
                    said.err().map(|e| format!(": {e}")).unwrap_or_default()
                ));
            }
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    /// 装载进 launchd。
    fn load(&self) -> Result<(), String> {
        let target = self.target();
        let mut said = Ok(());
        for attempt in 0..LOAD_TRIES {
            if attempt > 0 {
                std::thread::sleep(LOAD_PAUSE);
            }
            said = tools::launchd_bootstrap(&Self::domain(), &self.plist);
            if tools::launchd_loaded(&target) {
                return Ok(());
            }
        }
        Err(format!(
            "launchd did not load {}{}",
            self.plist.display(),
            said.err().map(|e| format!(": {e}")).unwrap_or_default()
        ))
    }
}

fn parent_of(path: &Path) -> Result<&Path, String> {
    path.parent()
        .ok_or_else(|| format!("{} has no parent folder", path.display()))
}

/// 现在的环境里设了哪些要带进任务的设置。
fn passed_on() -> Result<Vec<(&'static str, String)>, String> {
    let mut found = Vec::new();
    for key in PASSED_ON {
        if let Some(value) = std::env::var_os(key).filter(|value| !value.is_empty()) {
            let value = value
                .into_string()
                .map_err(|_| format!("The environment variable {key} is not valid UTF-8 and can't be written to the job file"))?;
            found.push((key, value));
        }
    }
    Ok(found)
}

/// 装好之后的情况。
#[derive(Debug)]
pub struct Installed {
    pub agent: Agent,
    /// 助手的 pid；限时内没看到它起来时是 `None`。
    pub running: Option<i32>,
    /// 带进任务环境的额外设置。
    pub passed_on: Vec<(&'static str, String)>,
}

/// 装上（或重装）后台助手：放好程序和任务文件，让 launchd 装载并启动。
pub fn install(places: &Places) -> Result<Installed, String> {
    tools::private_dir(&places.root)
        .map_err(|e| format!("Can't create {}: {e}", places.root.display()))?;
    // 根目录现在一定在了，换成真实路径再写进任务文件。
    let places = places.resettled();
    let agent = Agent::from_env(&places)?;
    let passed_on = passed_on()?;
    agent.stage(&places, &passed_on)?;
    // 已经装载着旧的：先卸掉、等它真的没了再装，不然 launchd 只会报一句“输入/输出错误”。
    agent.unload()?;
    agent.load()?;
    let begun = Instant::now();
    let running = loop {
        if let Some(pid) = helper::running(&places) {
            break Some(pid);
        }
        if begun.elapsed() >= START_LIMIT {
            break None;
        }
        std::thread::sleep(POLL);
    };
    Ok(Installed {
        agent,
        running,
        passed_on,
    })
}

/// 卸掉后台助手：从 launchd 里拿掉（它在跑的话会被结束），删任务文件和那份程序。日志留着。
pub fn uninstall(places: &Places) -> Result<Agent, String> {
    let agent = Agent::from_env(places)?;
    agent.unload()?;
    agent.unstage()?;
    Ok(agent)
}

/// 装着的那份程序和现在这份比。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Missing,
    Current,
    /// 和现在这份不一样：多半是重新编译过，还没重装。
    Different,
}

/// 后台助手现在的情况。
#[derive(Debug)]
pub struct Status {
    pub agent: Agent,
    pub plist_present: bool,
    pub loaded: bool,
    pub running: Option<i32>,
    pub program: Program,
}

pub fn status(places: &Places) -> Result<Status, String> {
    let agent = Agent::from_env(places)?;
    let program = match (
        std::fs::read(&agent.program),
        std::env::current_exe().and_then(std::fs::read),
    ) {
        (Err(_), _) => Program::Missing,
        (Ok(installed), Ok(current)) if installed == current => Program::Current,
        _ => Program::Different,
    };
    Ok(Status {
        plist_present: tools::exists(&agent.plist),
        loaded: tools::launchd_loaded(&agent.target()),
        running: helper::running(places),
        program,
        agent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn places(root: &Path) -> Places {
        Places::new(
            root.join("root"),
            root.join("Original.app"),
            root.join("apps"),
        )
    }

    fn agent(places: &Places, dir: &Path) -> Agent {
        Agent::new(places, "local.claude-profiles.test", dir).expect("标签合法")
    }

    #[test]
    fn the_task_file_says_what_to_run_and_where_things_are() {
        let places = places(Path::new("/nonexistent/a & b"));
        let agent = agent(&places, Path::new("/nonexistent/agents"));
        assert_eq!(
            agent.plist,
            Path::new("/nonexistent/agents/local.claude-profiles.test.plist")
        );
        assert_eq!(
            agent.program,
            Path::new("/nonexistent/a & b/root/bin/claude-profiles")
        );
        let text = agent
            .plist_text(&places, &[("CLAUDE_PROFILES_HELPER_SECS", "30".to_owned())])
            .expect("生成任务文件");
        for wanted in [
            "<key>Label</key>\n\t<string>local.claude-profiles.test</string>",
            // 路径里的 & 转义过。
            "<string>/nonexistent/a &amp; b/root/bin/claude-profiles</string>\n\t\t<string>helper</string>\n\t\t<string>run</string>",
            "<key>CLAUDE_PROFILES_ROOT</key>\n\t\t<string>/nonexistent/a &amp; b/root</string>",
            "<key>CLAUDE_PROFILES_ORIGINAL</key>\n\t\t<string>/nonexistent/a &amp; b/Original.app</string>",
            "<key>CLAUDE_PROFILES_APPS</key>\n\t\t<string>/nonexistent/a &amp; b/apps</string>",
            "<key>CLAUDE_PROFILES_HELPER_SECS</key>\n\t\t<string>30</string>",
            "<key>RunAtLoad</key>\n\t<true/>",
            "<key>SuccessfulExit</key>\n\t\t<false/>",
            // 不受 launchd 默认的限速，定时器也不被合并。
            "<key>ProcessType</key>\n\t<string>Interactive</string>",
            "<key>LegacyTimers</key>\n\t<true/>",
            "<key>StandardErrorPath</key>\n\t<string>/nonexistent/a &amp; b/root/helper.log</string>",
        ] {
            assert!(text.contains(wanted), "任务文件里没有 {wanted:?}：\n{text}");
        }
        // 平时不带任何额外设置。
        let plain = agent.plist_text(&places, &[]).expect("生成任务文件");
        assert!(!plain.contains("HELPER_SECS"), "{plain}");
    }

    #[test]
    fn the_task_file_is_a_valid_property_list() {
        let dir = TestDir::new("agent-lint");
        let places = places(dir.path());
        let agent = agent(&places, dir.path());
        let text = agent
            .plist_text(&places, &[("A_KEY", "<值> & 别的".to_owned())])
            .expect("生成任务文件");
        let file = dir.path().join("task.plist");
        std::fs::write(&file, text).expect("写文件");
        // 系统自带的 plutil 只读这个文件，检查它是不是合法的属性列表。
        let output = std::process::Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&file)
            .output()
            .expect("运行不了 plutil");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn odd_labels_are_refused() {
        let places = places(Path::new("/nonexistent"));
        let dir = Path::new("/nonexistent/agents");
        for label in ["", ".hidden", "a/b", "a b", "标签", "a\nb", "gui/501/x"] {
            assert!(Agent::new(&places, label, dir).is_err(), "{label:?}");
        }
        assert!(Agent::new(&places, "local.claude-profiles.helper", dir).is_ok());
        assert!(Agent::new(&places, "a-b_c.1", dir).is_ok());
    }

    #[test]
    fn files_are_put_in_place_and_taken_away() {
        let dir = TestDir::new("agent-stage");
        let places = places(dir.path());
        let agents = dir.path().join("agents");
        let agent = agent(&places, &agents);

        agent.stage(&places, &[]).expect("放文件");
        let me = std::env::current_exe().expect("取不到自己的路径");
        assert_eq!(
            std::fs::read(&agent.program).expect("读装好的程序"),
            std::fs::read(&me).expect("读自己"),
        );
        let text = std::fs::read_to_string(&agent.plist).expect("读任务文件");
        assert!(text.contains("<string>helper</string>"), "{text}");
        // 没有留下改名之前的临时文件。
        let names = |dir: &Path| -> Vec<String> {
            std::fs::read_dir(dir)
                .expect("列目录")
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names(&agents), ["local.claude-profiles.test.plist"]);
        assert_eq!(names(&places.root.join("bin")), ["claude-profiles"]);

        // 再放一次（重装）不出错。
        agent.stage(&places, &[]).expect("再放一次");
        agent.unstage().expect("拿掉");
        assert!(!tools::exists(&agent.plist));
        assert!(!tools::exists(&agent.program));
        assert!(!tools::exists(&places.root.join("bin")));
        agent.unstage().expect("本来就没有也不算错");
    }

    #[test]
    fn other_things_in_the_program_dir_are_kept() {
        let dir = TestDir::new("agent-keep");
        let places = places(dir.path());
        let agent = agent(&places, &dir.path().join("agents"));
        agent.stage(&places, &[]).expect("放文件");
        let other = places.root.join("bin/别的东西");
        std::fs::write(&other, "x").expect("写文件");
        agent.unstage().expect("拿掉");
        assert!(tools::exists(&other));
        assert!(!tools::exists(&agent.program));
    }
}
