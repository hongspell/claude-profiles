//! 端到端测试：用假 Claude 走完整的 建 profile → 启动 → 监护 → 删除。
//!
//! 这些测试会经 LaunchServices 真的启动进程（临时目录里的假应用），所以默认不跑：
//!
//! ```text
//! cargo test --release --test e2e -- --ignored
//! ```
//!
//! 只用临时目录里的东西：假的“原版”、假的默认数据目录、单独的根目录和包装应用目录。
//! 假 Claude 最多活 60 秒，测试中断了也不会留下进程。
//!
//! 后半部分是界面的测试：会在屏幕上开几个小的测试窗口（几秒钟，自己关），给它们画边框。
//! 这些测试不往菜单栏放东西，不发鼠标键盘事件，也不需要任何权限。屏幕锁着的时候系统会把新开的窗口
//! 缩一圈再报上来，边框对不上是必然的，所以“对得齐不齐”那几项只在没锁屏时检查，锁着就明说跳过。

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

const CLI: &str = env!("CARGO_BIN_EXE_claude-profiles");
const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister";

/// 这些测试都要起进程、看进程表，一个一个来。
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// `cargo test` 顺带编译出来的假 Claude：`target/<profile>/examples/fake_claude`。
fn fake_claude() -> PathBuf {
    let me = std::env::current_exe().expect("取不到测试程序自己的路径");
    let path = me
        .parent()
        .and_then(Path::parent)
        .expect("测试程序应该在 target/<profile>/deps 里")
        .join("examples/fake_claude");
    assert!(path.is_file(), "没有找到假 Claude：{}", path.display());
    // 只跑这一个测试文件（`--test e2e`）时 cargo 不会重编 example：源码改过而它没重编，
    // 测试就会拿着旧的假 Claude 跑出莫名其妙的结果。宁可在这里停下。
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
    };
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake_claude.rs");
    assert!(
        modified(&path) >= modified(&source),
        "假 Claude 比它的源码旧：先跑 cargo build --release --examples（或者不带 --test 跑全部测试）"
    );
    path
}

fn run(program: &str, args: &[&std::ffi::OsStr]) {
    let output = Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("运行不了 {program}：{e}"));
    assert!(
        output.status.success(),
        "{program} 失败：{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let begun = Instant::now();
    while !done() {
        assert!(begun.elapsed() < limit, "等了 {limit:?} 也没等到：{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 一次命令行调用的结果。
#[derive(Debug)]
struct Ran {
    ok: bool,
    out: String,
    err: String,
}

impl Ran {
    /// 这次启动走的是“已在运行，只激活”这条路。
    ///
    /// 假 Claude 没有事件循环，不会应答系统发给已运行应用的“重新打开”消息：它启动后头一秒左右，
    /// 系统还当它在启动，`open` 立即成功；之后 `open` 等 2 秒，报 -1712（消息超时）。
    /// 两种结果都说明监护进程只做了激活、没有再起一个。真 Claude 会应答。
    fn only_activated(&self) -> bool {
        (self.ok && self.out.contains("Already running"))
            || (!self.ok
                && self.err.contains("switching to it failed")
                && self.err.contains("-1712"))
    }
}

/// 进程表里的一个假 Claude 主进程。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Main {
    pid: i32,
    data_dir: String,
    path: PathBuf,
}

/// 一个测试自己的小天地。
struct World {
    dir: PathBuf,
    /// 放包装应用（和路由应用）的目录。平时在测试目录里；要让系统把链接交给路由的测试得放到临时目录外面，
    /// 因为临时目录里的应用系统不让接管协议。
    apps: PathBuf,
    _serial: MutexGuard<'static, ()>,
}

impl World {
    fn new(tag: &str) -> Self {
        Self::build(tag, false)
    }

    /// 包装应用和路由应用放在 `target/tmp` 下面（不在系统的临时目录里）。
    fn with_apps_in_target(tag: &str) -> Self {
        Self::build(tag, true)
    }

    fn build(tag: &str, apps_in_target: bool) -> Self {
        let serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir =
            std::env::temp_dir().join(format!("claude-profiles-e2e-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建不了测试目录");
        let dir = std::fs::canonicalize(&dir).expect("测试目录的真实路径取不到");
        let apps = if apps_in_target {
            let apps = Path::new(env!("CARGO_TARGET_TMPDIR"))
                .join(format!("e2e-apps-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&apps);
            std::fs::create_dir_all(&apps).expect("建不了放应用的目录");
            std::fs::canonicalize(&apps).expect("放应用的目录的真实路径取不到")
        } else {
            dir.join("apps")
        };
        let world = Self {
            dir,
            apps,
            _serial: serial,
        };
        world.install_original("1.0.0", &[]);
        world
    }

    fn root(&self) -> PathBuf {
        self.dir.join("root")
    }

    fn apps(&self) -> PathBuf {
        self.apps.clone()
    }

    fn original(&self) -> PathBuf {
        self.dir.join("Original/Claude.app")
    }

    /// 假装是 Claude 的默认数据目录。真的那个，测试碰都不碰。
    fn default_data(&self) -> PathBuf {
        self.dir.join("default-data/Claude")
    }

    fn copy(&self, name: &str) -> PathBuf {
        self.root().join(format!("Copies.noindex/{name}.app"))
    }

    fn wrapper(&self, name: &str) -> PathBuf {
        self.apps().join(format!("{name}.app"))
    }

    fn data_dir(&self, name: &str) -> PathBuf {
        self.root().join(format!("profiles/{name}/Claude-{name}"))
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.root().join(format!("logs/{name}.log"))).unwrap_or_default()
    }

    fn helper_log(&self) -> String {
        std::fs::read_to_string(self.root().join("helper.log")).unwrap_or_default()
    }

    /// 全局的告警记录。
    fn alerts(&self) -> String {
        std::fs::read_to_string(self.root().join("alerts.log")).unwrap_or_default()
    }

    /// 模拟的安装器状态文件。平时不存在。
    fn installer_state(&self) -> PathBuf {
        self.dir.join("ShipItState.plist")
    }

    /// 像真的安装器那样写状态文件：它要去替换 `target` 这个应用包。
    fn arm_installer(&self, target: &Path) {
        // 真的状态文件里斜杠是转义过的。
        let url = format!("file://{}/", target.display()).replace('/', "\\/");
        std::fs::write(
            self.installer_state(),
            format!(
                "{{\"launchAfterInstallation\":true,\"bundleIdentifier\":\"com.anthropic.claudefordesktop\",\"targetBundleURL\":\"{url}\"}}"
            ),
        )
        .expect("写安装器状态文件");
    }

    /// Claude 在“退出并安装”之前写在数据目录里的标记。
    fn leave_update_marker(&self, name: &str, from: &str, to: &str) {
        std::fs::write(
            self.data_dir(name).join("update-attempt"),
            format!("{{\"fromVersion\":\"{from}\",\"toVersion\":\"{to}\",\"ts\":1796270000000}}"),
        )
        .expect("写更新标记");
    }

    /// 让系统直接打开一个应用包、不带任何参数：点副本自己的图标、登录时恢复、安装器装完拉起，都是这样。
    /// 它起来之后可能马上被后台助手结束，那时 `open` 会报错，所以不看它的结果。
    fn open_bare(&self, app: &Path) {
        let _ = Command::new("/usr/bin/open")
            .arg("-n")
            .arg(app)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// 起一个后台助手，等它开始盯着才返回。它最多活 40 秒：测试中断了也不会留下它。
    fn start_helper(&self, env: &[(&str, &str)]) -> HelperProc {
        let started = |world: &Self| {
            world
                .helper_log()
                .matches("Background helper started")
                .count()
        };
        let before = started(self);
        let child = self
            .command(&["helper", "run"], &[("CLAUDE_PROFILES_HELPER_SECS", "40")])
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("起不了后台助手");
        let helper = HelperProc { child };
        wait_until("后台助手开始盯着", Duration::from_secs(5), || {
            started(self) > before
        });
        helper
    }

    /// 这个 profile 现在只有一个假 Claude 在跑，带着它自己的数据目录，并且监护进程已经确认过。
    fn runs_properly(&self, name: &str) -> Option<Main> {
        let mains = self.mains();
        let confirmed = self.log(name).contains("data folder confirmed");
        match mains.as_slice() {
            [only] if confirmed && Path::new(&only.data_dir) == self.data_dir(name) => {
                Some(only.clone())
            }
            _ => None,
        }
    }

    /// 装上（或换掉）假的原版，像安装器那样整个替换。`settings` 是放进包里决定它行为的文件。
    fn install_original(&self, version: &str, settings: &[(&str, &Path)]) {
        let app = self.original();
        let _ = std::fs::remove_dir_all(&app);
        let contents = app.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).expect("建目录");
        std::fs::create_dir_all(contents.join("Resources")).expect("建目录");
        std::fs::copy(fake_claude(), contents.join("MacOS/Claude")).expect("放假 Claude");
        std::fs::write(contents.join("Info.plist"), info_plist(version)).expect("写 Info.plist");
        // 真的 Claude 包里有辅助程序，应用内重启就是靠它；假的也放一个（同一个程序，按参数分角色）。
        let helper = contents.join("Frameworks/Claude Helper.app/Contents");
        std::fs::create_dir_all(helper.join("MacOS")).expect("建目录");
        std::fs::copy(fake_claude(), helper.join("MacOS/Claude Helper")).expect("放辅助程序");
        std::fs::write(helper.join("Info.plist"), helper_plist()).expect("写 Info.plist");
        for (name, value) in settings {
            std::fs::write(
                contents.join("Resources").join(name),
                value.as_os_str().as_encoded_bytes(),
            )
            .expect("写设置");
        }
        // 真的原版有完整签名，克隆出来的副本要过签名检查；假的也签一个（连里面的辅助程序一起）。
        run(
            "/usr/bin/codesign",
            &[
                "--force".as_ref(),
                "--deep".as_ref(),
                "--sign".as_ref(),
                "-".as_ref(),
                app.as_os_str(),
            ],
        );
    }

    fn cli(&self, args: &[&str]) -> Ran {
        self.cli_with(args, &[])
    }

    /// 所有命令都带的环境：位置全指到测试目录里，包括安装器状态文件和 launchd 任务的名字。
    /// 机器上真的那些（真的默认数据目录、真的安装器状态文件、真的后台助手任务），测试看都不看。
    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut command = Command::new(CLI);
        command
            .args(args)
            .env("CLAUDE_PROFILES_ROOT", self.root())
            .env("CLAUDE_PROFILES_ORIGINAL", self.original())
            .env("CLAUDE_PROFILES_APPS", self.apps())
            .env("CLAUDE_PROFILES_DEFAULT_DATA", self.default_data())
            .env("CLAUDE_PROFILES_INSTALLER_STATE", self.installer_state())
            .env("CLAUDE_PROFILES_AGENTS_DIR", self.dir.join("agents"))
            .env(
                "CLAUDE_PROFILES_AGENT_LABEL",
                format!("local.claude-profiles.e2e-{}", std::process::id()),
            )
            // 界面进程默认不起：大多数测试看的是进程和文件。要它的测试自己打开（`WITH_UI`）。
            .env("CLAUDE_PROFILES_UI", "off")
            // 链接路由只看这个测试目录里的假 Claude：这台机器上真的在跑的 Claude，一条链接都不能递过去。
            .env("CLAUDE_PROFILES_ROUTE_SCOPE", &self.dir)
            .envs(env.iter().copied());
        command
    }

    fn cli_with(&self, args: &[&str], env: &[(&str, &str)]) -> Ran {
        let output = self
            .command(args, env)
            .output()
            .expect("运行不了 claude-profiles");
        Ran {
            ok: output.status.success(),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn must(&self, args: &[&str]) -> Ran {
        let ran = self.cli(args);
        assert!(ran.ok, "{args:?} 应该成功：{ran:?}");
        ran
    }

    /// 事后检查应该发现问题：退出码不是 0，输出里有这句话。
    fn check_finds(&self, wanted: &str) -> Ran {
        let ran = self.cli(&["check"]);
        assert!(
            !ran.ok && ran.out.contains(wanted),
            "check 应该报出 {wanted:?}：{ran:?}"
        );
        ran
    }

    /// 这个测试目录里正在跑的假 Claude 主进程（别处的 Claude 一概不看）。
    fn mains(&self) -> Vec<Main> {
        let listing = self.must(&["probe", "claudes"]).out;
        let mut mains = Vec::new();
        let mut lines = listing.lines();
        // 每个进程两行：`pid N  数据目录 D`，下一行缩进着可执行文件的路径。
        while let (Some(head), Some(path)) = (lines.next(), lines.next()) {
            let (pid, data_dir) = head
                .strip_prefix("pid ")
                .and_then(|rest| rest.split_once("  data folder "))
                .unwrap_or_else(|| panic!("看不懂 probe claudes 的输出：{head:?}"));
            let path = PathBuf::from(path.trim());
            if path.starts_with(&self.dir) {
                mains.push(Main {
                    pid: pid.parse().expect("pid 应该是数字"),
                    data_dir: data_dir.to_owned(),
                    path,
                });
            }
        }
        mains
    }

    fn assert_nothing_running(&self) {
        let mains = self.mains();
        assert!(mains.is_empty(), "不该有假 Claude 在跑：{mains:?}");
    }

    fn kill(&self, pid: i32) {
        let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
    }

    /// 强杀启动了这个 profile 的监护进程：Claude 还在跑，但没人看着了，锁也放开了。
    fn kill_guard(&self, name: &str) {
        let log = self.log(name);
        // 日志每行是 `时间 [监护进程 pid] 内容`。
        let guard: i32 = log
            .lines()
            .rev()
            .find(|line| line.contains("Started"))
            .and_then(|line| line.split_once('[')?.1.split_once(']')?.0.parse().ok())
            .unwrap_or_else(|| panic!("日志里找不到监护进程的 pid：{log}"));
        run("/bin/kill", &["-9".as_ref(), guard.to_string().as_ref()]);
        std::thread::sleep(Duration::from_millis(100));
    }

    /// 结束一个假 Claude，并等看着它的监护进程收工（放开锁）。
    fn quit(&self, name: &str, pid: i32) {
        let ended = |world: &Self| world.log(name).matches("guard finished").count();
        let before = ended(self);
        self.kill(pid);
        wait_until("监护进程收工", Duration::from_secs(5), || {
            ended(self) > before
        });
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let begun = Instant::now();
        loop {
            let mains = self.mains_quietly();
            if mains.is_empty() || begun.elapsed() > Duration::from_secs(5) {
                break;
            }
            for pid in mains {
                self.kill(pid);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // 让系统忘掉这里登记过的假应用，再删目录。删 profile 时监护进程可能还差一步才放开锁，多试几次。
        // 假的“原版”有的测试也打开过，一并注销。
        let _ = Command::new(LSREGISTER)
            .args(["-u", "-R"])
            .arg(self.original())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for name in self.profile_names() {
            for _ in 0..40 {
                if self.cli(&["profile", "delete", &name, "--with-data"]).ok {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if !self.apps.starts_with(&self.dir) {
            let _ = Command::new(LSREGISTER)
                .args(["-u", "-R"])
                .arg(&self.apps)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = std::fs::remove_dir_all(&self.apps);
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl World {
    /// 收尾时用：不能 panic。
    fn mains_quietly(&self) -> Vec<i32> {
        let listing = self.cli(&["probe", "claudes"]).out;
        let mut pids = Vec::new();
        let mut lines = listing.lines();
        while let (Some(head), Some(path)) = (lines.next(), lines.next()) {
            if Path::new(path.trim()).starts_with(&self.dir)
                && let Some(pid) = head
                    .strip_prefix("pid ")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|pid| pid.parse().ok())
            {
                pids.push(pid);
            }
        }
        pids
    }

    fn profile_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for dir in [self.root().join("profiles"), self.apps()] {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let name = name.strip_suffix(".app").unwrap_or(&name).to_owned();
                if !name.starts_with('.') && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }
}

/// 测试自己起的后台助手。离开作用域时结束它。
struct HelperProc {
    child: Child,
}

impl HelperProc {
    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for HelperProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 把一个应用包的版本号改掉，像是它自己装了更新。
fn set_version(app: &Path, version: &str) {
    std::fs::write(app.join("Contents/Info.plist"), info_plist(version)).expect("改版本号");
}

fn set_modified(path: &Path, when: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|file| file.set_modified(when))
        .expect("改修改时间");
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key>
	<string>Claude</string>
	<key>CFBundleIdentifier</key>
	<string>local.claude-profiles.test.fake-claude</string>
	<key>CFBundleName</key>
	<string>Fake Claude</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{version}</string>
	<key>LSUIElement</key>
	<true/>
</dict>
</plist>
"#
    )
}

fn helper_plist() -> String {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key>
	<string>Claude Helper</string>
	<key>CFBundleIdentifier</key>
	<string>local.claude-profiles.test.fake-claude.helper</string>
	<key>CFBundleName</key>
	<string>Fake Claude Helper</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleVersion</key>
	<string>1</string>
	<key>LSUIElement</key>
	<true/>
</dict>
</plist>
"#
    .to_owned()
}

fn version_of(app: &Path) -> String {
    let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap_or_default();
    plist
        .split_once("<key>CFBundleShortVersionString</key>")
        .and_then(|(_, rest)| rest.split_once("<string>"))
        .and_then(|(_, rest)| rest.split_once("</string>"))
        .map(|(version, _)| version.to_owned())
        .unwrap_or_default()
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_profile_is_created_launched_guarded_and_deleted() {
    let world = World::new("basic");
    let name = "测试1";

    let created = world.must(&["profile", "create", name]);
    assert!(created.out.contains("Created"), "{created:?}");
    assert!(world.copy(name).join("Contents/MacOS/Claude").is_file());
    assert!(
        world
            .wrapper(name)
            .join("Contents/MacOS/launcher")
            .is_file()
    );
    assert_eq!(version_of(&world.copy(name)), "1.0.0");
    // 还没启动：没有进程。
    world.assert_nothing_running();

    let first = world.must(&["launch", name]);
    assert!(first.out.contains("Started"), "{first:?}");
    let mains = world.mains();
    assert_eq!(mains.len(), 1, "{mains:?}");
    // 它从这个 profile 的副本运行，命令行带的正是这个 profile 的数据目录，文件也确实开在里面。
    assert!(mains[0].path.starts_with(world.copy(name)), "{mains:?}");
    assert_eq!(Path::new(&mains[0].data_dir), world.data_dir(name));
    assert!(world.data_dir(name).join("fake-claude.open").is_file());
    assert!(!world.default_data().exists());

    // 重复启动：只激活，不起第二个。
    let second = world.cli(&["launch", name]);
    assert!(second.only_activated(), "{second:?}");
    assert_eq!(world.mains(), mains);

    // 运行着的不能删，也不能重建。
    for args in [
        ["profile", "delete", name, "--with-data"].as_slice(),
        ["profile", "create", name].as_slice(),
    ] {
        let refused = world.cli(args);
        assert!(
            !refused.ok && refused.err.contains("quit it first"),
            "{refused:?}"
        );
    }
    assert!(world.data_dir(name).join("fake-claude.open").is_file());

    // Claude 退出，监护进程跟着收工。
    world.quit(name, mains[0].pid);
    world.assert_nothing_running();

    // 删 profile 默认留着数据；之后启动不了；同名再建接回数据。
    let deleted = world.must(&["profile", "delete", name]);
    assert!(deleted.out.contains("The data is kept"), "{deleted:?}");
    assert!(!world.wrapper(name).exists() && !world.copy(name).exists());
    let gone = world.cli(&["launch", name]);
    assert!(
        !gone.ok && gone.err.contains("There is no profile named"),
        "{gone:?}"
    );
    world.assert_nothing_running();
    let again = world.must(&["profile", "create", name]);
    assert!(again.out.contains("existing data kept"), "{again:?}");

    let purged = world.must(&["profile", "delete", name, "--with-data"]);
    assert!(purged.out.contains("deleted too"), "{purged:?}");
    assert!(!world.root().join("profiles").join(name).exists());
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn launches_at_the_same_moment_start_one_claude() {
    let world = World::new("race");
    let name = "并发";
    world.must(&["profile", "create", name]);

    let results: Vec<Ran> = std::thread::scope(|scope| {
        let launches: Vec<_> = (0..4)
            .map(|_| scope.spawn(|| world.cli(&["launch", name])))
            .collect();
        launches
            .into_iter()
            .map(|launch| launch.join().expect("启动线程出错"))
            .collect()
    });
    let started = results
        .iter()
        .filter(|ran| ran.ok && ran.out.contains("Started"))
        .count();
    let activated = results.iter().filter(|ran| ran.only_activated()).count();
    assert_eq!((started, activated), (1, 3), "{results:?}");
    let mains = world.mains();
    assert_eq!(mains.len(), 1, "{mains:?}");
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_claude_that_ignores_the_flag_is_stopped() {
    let world = World::new("ignored-flag");
    let name = "x";
    // 这个假 Claude 不理 --user-data-dir，照旧去开“默认数据目录”里的文件。
    world.install_original(
        "1.0.0",
        &[("open-elsewhere", world.default_data().as_path())],
    );
    world.must(&["profile", "create", name]);

    let ran = world.cli(&["launch", name]);
    assert!(!ran.ok, "{ran:?}");
    assert!(
        ran.err.contains("no longer accepts --user-data-dir"),
        "{ran:?}"
    );
    assert!(ran.err.contains("ended it"), "{ran:?}");
    world.assert_nothing_running();
    assert!(!world.data_dir(name).join("fake-claude.open").exists());
    // 失败之后锁已经放开，可以马上删。
    world.must(&["profile", "delete", name, "--with-data"]);
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_claude_that_never_opens_its_data_dir_is_stopped() {
    let world = World::new("unconfirmed");
    let name = "x";
    // 这个假 Claude 把文件开在一个不相干的地方：既不是数据目录，也不是默认目录。
    world.install_original(
        "1.0.0",
        &[("open-elsewhere", world.dir.join("somewhere-else").as_path())],
    );
    world.must(&["profile", "create", name]);

    let begun = Instant::now();
    let ran = world.cli_with(&["launch", name], &[("CLAUDE_PROFILES_CONFIRM_SECS", "2")]);
    assert!(!ran.ok, "{ran:?}");
    assert!(ran.err.contains("within 2 seconds of starting"), "{ran:?}");
    assert!(begun.elapsed() >= Duration::from_secs(2));
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_copy_follows_the_original_only_between_runs() {
    let world = World::new("update");
    let name = "x";
    world.must(&["profile", "create", name]);
    assert_eq!(version_of(&world.copy(name)), "1.0.0");

    // 原版更新了：下次启动时换上。
    world.install_original("2.0.0", &[]);
    let ran = world.must(&["launch", name]);
    assert!(
        ran.out.contains("Started") && ran.out.contains("version 2.0.0"),
        "{ran:?}"
    );
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");

    // 运行期间原版又更新了：正在运行的副本不动。
    world.install_original("3.0.0", &[]);
    let ran = world.cli(&["launch", name]);
    assert!(ran.only_activated(), "{ran:?}");
    assert_eq!(version_of(&world.copy(name)), "2.0.0");
    assert_eq!(world.mains(), running);

    // 退出重开才换。
    world.quit(name, running[0].pid);
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 3.0.0"), "{ran:?}");
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");

    // 原版被回退：副本不降级。
    world.quit(name, running[0].pid);
    world.install_original("2.5.0", &[]);
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 3.0.0"), "{ran:?}");
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");

    // 原版不在了：副本照用。
    world.quit(name, running[0].pid);
    std::fs::remove_dir_all(world.original()).expect("拿掉原版");
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 3.0.0"), "{ran:?}");
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_broken_copy_is_repaired_at_launch() {
    let world = World::new("repair");
    let name = "x";
    world.must(&["profile", "create", name]);
    std::fs::remove_file(world.copy(name).join("Contents/Info.plist")).expect("弄坏副本");

    let ran = world.must(&["launch", name]);
    assert!(
        ran.out.contains("Started") && ran.out.contains("version 1.0.0"),
        "{ran:?}"
    );
    assert_eq!(world.mains().len(), 1);
    assert!(
        world
            .log(name)
            .contains("Cloned the copy from the original")
    );
}

/// 用模拟的原版和副本把启动决策的每个分支都走到：`plan` 说打算怎么办，`launch` 就真的这么办。
#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn each_launch_decision_is_reached_with_simulated_bundles() {
    const USE: &str = "Starting with the existing copy";
    const CLONE: &str = "Cloning the copy again from the original, then starting";
    const REFUSE: &str =
        "Not starting: The copy is unusable, and the original can't be used to clone a new one";
    let world = World::new("branches");
    let name = "x";
    world.must(&["profile", "create", name]);
    let copy = world.copy(name);
    let decided = || {
        let plan = world.must(&["plan", name]).out;
        plan.rsplit_once("Decision\n")
            .map(|(_, decision)| decision.trim().to_owned())
            .unwrap_or_else(|| panic!("看不懂 plan 的输出：{plan}"))
    };

    // 副本和原版一样：直接用。
    assert_eq!(decided(), USE);

    // 副本整个没了，原版在：克隆一份。
    std::fs::remove_dir_all(&copy).expect("拿掉副本");
    assert_eq!(decided(), CLONE);
    let ran = world.must(&["launch", name]);
    assert!(
        ran.out.contains("Started") && ran.out.contains("version 1.0.0"),
        "{ran:?}"
    );
    assert!(
        world
            .log(name)
            .contains("Cloned the copy from the original")
    );

    // 已在运行：只激活。这时候原版变没变都不看。
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");
    let activate = format!(
        "Already running (pid {}); only bringing it to the front",
        running[0].pid
    );
    assert_eq!(decided(), activate);
    world.install_original("2.0.0", &[]);
    assert_eq!(decided(), activate);
    world.quit(name, running[0].pid);

    // 原版比副本新：重新克隆。
    assert_eq!(decided(), CLONE);
    // 副本比原版新（关闭自更新失效之后就是这个样子）：不降级。
    set_version(&copy, "3.0.0");
    assert_eq!(decided(), USE);
    // 原版读不出版本号、原版整个没了：副本是好的就用副本。
    std::fs::remove_file(world.original().join("Contents/Info.plist")).expect("弄坏原版");
    assert_eq!(decided(), USE);
    std::fs::remove_dir_all(world.original()).expect("拿掉原版");
    assert_eq!(decided(), USE);

    // 副本坏了，原版也没有：不启动，说清楚为什么，也不留下任何进程。
    std::fs::remove_file(copy.join("Contents/Info.plist")).expect("弄坏副本");
    assert_eq!(decided(), REFUSE);
    let ran = world.cli(&["launch", name]);
    assert!(
        !ran.ok
            && ran.err.contains(
                "The copy is unusable, and the original can't be used to clone a new one"
            ),
        "{ran:?}"
    );
    world.assert_nothing_running();
    // 副本整个没了也一样。
    std::fs::remove_dir_all(&copy).expect("拿掉副本");
    assert_eq!(decided(), REFUSE);
    let ran = world.cli(&["launch", name]);
    assert!(
        !ran.ok && ran.err.contains("can't be used to clone"),
        "{ran:?}"
    );
    world.assert_nothing_running();
    assert!(!copy.exists(), "不该留下半个副本");

    // 原版回来了：下次启动自己好起来。
    world.install_original("2.0.0", &[]);
    assert_eq!(decided(), CLONE);
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 2.0.0"), "{ran:?}");
    assert_eq!(world.mains().len(), 1);
}

/// 重新克隆不成：原版正被安装器换到一半，克隆出来的包过不了签名检查
/// （“克隆期间原版变了”走的也是这条路，那一种在 `copy.rs` 的单元测试里模拟）。
/// 旧副本还能用，这次就先用它、下次启动再试；没有能用的副本就不启动。
#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_reclone_that_fails_keeps_the_old_copy_or_refuses() {
    let world = World::new("reclone-fails");
    let name = "x";
    world.must(&["profile", "create", name]);
    let copy = world.copy(name);
    let copies = || {
        let mut names: Vec<String> = std::fs::read_dir(world.root().join("Copies.noindex"))
            .expect("列副本目录")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    // 包里多出一个签名里没有的文件：版本号读得出，签名检查过不了。
    let half_installed = |version: &str| {
        world.install_original(version, &[]);
        std::fs::write(
            world.original().join("Contents/Resources/half-written"),
            "x",
        )
        .expect("弄坏原版的签名");
    };

    half_installed("2.0.0");
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 1.0.0"), "{ran:?}");
    let log = world.log(name);
    assert!(
        log.contains("Cloning again failed (the cloned bundle failed its check")
            && log.contains("using the existing copy this time (version 1.0.0)"),
        "{log}"
    );
    assert_eq!(version_of(&copy), "1.0.0");
    assert_eq!(copies(), ["x.app"], "不该留下克隆到一半的东西");
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");
    world.quit(name, running[0].pid);

    // 原版装好了：下次启动换上。
    world.install_original("2.0.0", &[]);
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 2.0.0"), "{ran:?}");
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");
    world.quit(name, running[0].pid);

    // 副本没了，原版又装到一半：没有能启动的东西，说清楚为什么，也不留下半个副本。
    std::fs::remove_dir_all(&copy).expect("拿掉副本");
    half_installed("3.0.0");
    let ran = world.cli(&["launch", name]);
    assert!(
        !ran.ok
            && ran
                .err
                .contains("Cloning the copy failed, and there is no usable older copy"),
        "{ran:?}"
    );
    world.assert_nothing_running();
    assert_eq!(copies(), Vec::<String>::new());
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_wrapper_app_launches_its_profile() {
    let world = World::new("wrapper");
    let name = "包装 测试";
    world.must(&["profile", "create", name]);
    let wrapper = world.wrapper(name);

    // 和从 Dock、Finder 点开走同一条路：让 LaunchServices 打开包装应用。
    // 经系统启动的进程拿不到测试的环境变量，要的那几个让 `open` 带过去：不起界面进程；
    // 万一弹了提示框（下面第二次点击，假 Claude 切不到前台时会弹），1 秒后自己关。
    let open_wrapper = || {
        run(
            "/usr/bin/open",
            &[
                "--env".as_ref(),
                "CLAUDE_PROFILES_UI=off".as_ref(),
                "--env".as_ref(),
                "CLAUDE_PROFILES_ALERT_SECS=1".as_ref(),
                wrapper.as_os_str(),
            ],
        );
    };
    open_wrapper();
    wait_until("假 Claude 起来", Duration::from_secs(10), || {
        world.mains().len() == 1
    });
    wait_until(
        "监护进程确认数据目录",
        Duration::from_secs(10),
        || world.log(name).contains("data folder confirmed"),
    );
    let mains = world.mains();
    assert_eq!(Path::new(&mains[0].data_dir), world.data_dir(name));
    assert!(mains[0].path.starts_with(world.copy(name)), "{mains:?}");

    // 第一次成了：包装应用没有弹任何东西。
    assert!(
        !world.log(name).contains("showing an alert"),
        "{}",
        world.log(name)
    );

    // 再点一次：只激活。
    open_wrapper();
    wait_until("第二次点击被处理", Duration::from_secs(10), || {
        let log = world.log(name);
        log.contains("brought to the front") || log.contains("switching to it failed")
    });
    assert_eq!(world.mains(), mains);
    // 假 Claude 不应答“切到前台”，那时包装应用会弹提示框：等它自己关掉，不留窗口和进程。
    if world.log(name).contains("switching to it failed") {
        wait_until("提示框自己关掉", Duration::from_secs(10), || {
            world.log(name).contains("Alert closed")
        });
    }

    // 包装应用自己的进程早就退出了，留下的只有监护进程；Claude 一退它也退。
    world.quit(name, mains[0].pid);
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn relaunching_right_after_quitting_starts_a_fresh_one() {
    let world = World::new("requit");
    let name = "x";
    world.must(&["profile", "create", name]);
    world.must(&["launch", name]);
    for round in 0..4 {
        let before = world.mains();
        assert_eq!(before.len(), 1, "第 {round} 轮开始前：{before:?}");
        // 不等它退干净，也不等上一个监护进程收工，马上再启动。
        world.kill(before[0].pid);
        let ran = world.must(&["launch", name]);
        assert!(ran.out.contains("Started"), "第 {round} 轮：{ran:?}");
        let after = world.mains();
        assert_eq!(after.len(), 1, "第 {round} 轮之后：{after:?}");
        assert_ne!(after[0].pid, before[0].pid, "第 {round} 轮应该是新起的进程");
    }
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn an_instance_left_without_a_guard_is_taken_over() {
    let world = World::new("adopt");
    let name = "x";
    world.must(&["profile", "create", name]);
    world.must(&["launch", name]);
    let mains = world.mains();
    assert_eq!(mains.len(), 1, "{mains:?}");

    world.kill_guard(name);
    assert_eq!(world.mains(), mains, "监护进程没了，Claude 应该不受影响");

    // 再启动：不起新的；能切到前台的话就接过监护。
    let ran = world.cli(&["launch", name]);
    assert!(ran.only_activated(), "{ran:?}");
    assert_eq!(world.mains(), mains);
    // 接手之前照样验证过数据目录：日志里这句话启动时有一次，接手时又有一次。
    assert_eq!(
        world
            .log(name)
            .matches(": data folder confirmed in")
            .count(),
        2
    );
    if ran.ok {
        assert!(ran.out.contains("now guarded"), "{ran:?}");
        // 新的监护进程拿着锁，并且会等到 Claude 退出。
        let refused = world.cli(&["profile", "delete", name]);
        assert!(
            !refused.ok && refused.err.contains("quit it first"),
            "{refused:?}"
        );
        world.quit(name, mains[0].pid);
    }
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn an_instance_taken_over_is_verified_like_a_new_one() {
    let world = World::new("adopt-check");
    let name = "x";
    world.must(&["profile", "create", name]);
    world.must(&["launch", name]);
    let mains = world.mains();
    assert_eq!(mains.len(), 1, "{mains:?}");
    world.kill_guard(name);
    assert_eq!(world.mains(), mains);

    // 接手时把它的数据目录说成“默认数据目录”：它开着那里面的文件，等于参数没有生效。
    let data_dir = world.data_dir(name);
    let ran = world.cli_with(
        &["launch", name],
        &[(
            "CLAUDE_PROFILES_DEFAULT_DATA",
            data_dir.to_str().expect("路径"),
        )],
    );
    assert!(!ran.ok, "{ran:?}");
    assert!(
        ran.err.contains("no longer accepts --user-data-dir"),
        "{ran:?}"
    );
    assert!(ran.err.contains("ended it"), "{ran:?}");
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_copy_started_without_the_flag_is_stopped_and_reopened_properly() {
    let world = World::new("stray");
    let name = "x";
    world.must(&["profile", "create", name]);
    let _helper = world.start_helper(&[]);

    world.open_bare(&world.copy(name));
    let mut proper = None;
    wait_until(
        "后台助手拦下它并带参数重开",
        Duration::from_secs(15),
        || {
            proper = world.runs_properly(name);
            proper.is_some()
        },
    );
    let proper = proper.expect("刚等到的");
    let helper_log = world.helper_log();
    assert_eq!(
        helper_log.matches("Intercepted pid").count(),
        1,
        "{helper_log}"
    );
    // 刚启动就被认出来：直接强杀，不等它碰数据。
    assert!(helper_log.contains("killing it"), "{helper_log}");
    assert!(helper_log.contains("Started a guard"), "{helper_log}");
    assert!(world.log(name).contains("Started"), "{}", world.log(name));
    // “默认数据目录”没有被碰过。
    assert!(!world.default_data().exists());

    // 重开的那个带着参数：助手认得它，不动它。
    wait_until(
        "助手认出重开的那个",
        Duration::from_secs(5),
        || {
            world
                .helper_log()
                .contains("started with its data folder argument; leaving it alone")
        },
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(world.mains(), std::slice::from_ref(&proper));
    assert_eq!(world.helper_log().matches("Intercepted pid").count(), 1);

    world.quit(name, proper.pid);
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_proper_launch_and_a_claude_elsewhere_are_left_alone() {
    let world = World::new("left-alone");
    let name = "x";
    world.must(&["profile", "create", name]);
    let _helper = world.start_helper(&[]);

    world.must(&["launch", name]);
    wait_until(
        "助手认出带参数的那个",
        Duration::from_secs(5),
        || {
            world
                .helper_log()
                .contains("started with its data folder argument; leaving it alone")
        },
    );
    // “原版”自己不带参数启动：那是用户在用原版，它不在我们的副本目录里，不归我们管。
    world.open_bare(&world.original());
    wait_until(
        "原版的假 Claude 起来",
        Duration::from_secs(10),
        || world.mains().len() == 2,
    );
    std::thread::sleep(Duration::from_secs(1));
    let mains = world.mains();
    assert_eq!(mains.len(), 2, "{mains:?}");
    assert!(
        mains
            .iter()
            .any(|main| main.data_dir == "(default)" && main.path.starts_with(world.original())),
        "{mains:?}"
    );
    let helper_log = world.helper_log();
    assert!(!helper_log.contains("Intercepted"), "{helper_log}");
    // 事后检查也不把它们当问题。
    world.must(&["check"]);
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_copy_that_keeps_starting_bare_is_always_stopped_but_not_reopened_forever() {
    let world = World::new("brake");
    let name = "x";
    world.must(&["profile", "create", name]);
    let _helper = world.start_helper(&[]);
    let count = |text: &str, what: &str| text.matches(what).count();
    // 监护进程每次启动阶段结束都会在日志里留一句：启动了、只激活了、或者切不过去。
    let settled = |world: &World| {
        let log = world.log(name);
        count(&log, "Started (pid")
            + count(&log, "brought to the front")
            + count(&log, "switching to it failed")
    };

    let mut first = None;
    for round in 1..=4 {
        world.open_bare(&world.copy(name));
        wait_until(
            &format!("第 {round} 个被拦下"),
            Duration::from_secs(10),
            || count(&world.helper_log(), "Intercepted pid") == round,
        );
        if round == 1 {
            wait_until("第一次重开", Duration::from_secs(15), || {
                first = world.runs_properly(name);
                first.is_some()
            });
        }
        if round <= 3 {
            // 前三次都重开（第二、三次发现它已经在运行，只是切到前台）。
            wait_until(
                &format!("第 {round} 次重开有了结果"),
                Duration::from_secs(15),
                || settled(&world) == round,
            );
        }
    }
    // 第四次：只结束，不再重开，并且留下一条告警。
    wait_until("刹车生效", Duration::from_secs(10), || {
        world
            .helper_log()
            .contains("this time it is only ended, not reopened")
    });
    let helper_log = world.helper_log();
    assert_eq!(count(&helper_log, "Started a guard"), 3, "{helper_log}");
    assert!(
        world
            .alerts()
            .contains("this time it is only ended, not reopened"),
        "{}",
        world.alerts()
    );
    // 四个不带参数的都没了，一直在跑的还是第一次重开的那个。
    wait_until("只剩正常的那个", Duration::from_secs(5), || {
        world.mains().len() == 1
    });
    assert_eq!(world.mains(), [first.expect("第一轮等到的")]);
    assert!(!world.default_data().exists());
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_bare_copy_already_running_is_dealt_with_when_the_helper_starts() {
    let world = World::new("sweep");
    let name = "x";
    world.must(&["profile", "create", name]);

    // 助手还没起来的时候，副本就不带参数地跑起来了（登录时系统恢复应用，可能比助手早一步）。
    world.open_bare(&world.copy(name));
    wait_until(
        "不带参数的假 Claude 起来",
        Duration::from_secs(10),
        || world.mains().len() == 1,
    );
    let stray = world.mains().remove(0);
    assert_eq!(stray.data_dir, "(default)", "{stray:?}");
    // 没有助手的时候，事后检查看得见它。
    let seen = world.check_finds("is running without --user-data-dir");
    assert!(
        seen.out.contains("Background helper: not running"),
        "{seen:?}"
    );
    assert!(seen.out.contains(&format!("pid {}", stray.pid)), "{seen:?}");

    // 它已经跑了一阵：助手先请它退出，而不是直接强杀。
    std::thread::sleep(Duration::from_millis(2200));
    let _helper = world.start_helper(&[]);
    let mut proper = None;
    wait_until(
        "助手处理掉它并重开",
        Duration::from_secs(15),
        || {
            proper = world.runs_properly(name);
            proper.is_some()
        },
    );
    assert_ne!(proper.expect("刚等到的").pid, stray.pid);
    let helper_log = world.helper_log();
    assert!(helper_log.contains("asking it to quit"), "{helper_log}");
    let clean = world.must(&["check"]);
    assert!(
        clean.out.contains("Background helper: running"),
        "{clean:?}"
    );
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_bare_process_that_the_system_did_not_start_is_left_alone() {
    let world = World::new("child");
    let name = "x";
    world.must(&["profile", "create", name]);

    // 不经过系统、直接执行副本的主程序：它是这个测试进程的子进程。
    // Claude 自己起的子进程如果用了主程序，就是这个样子，不能把它当成“有人不带参数启动了副本”。
    let mut child = Command::new(world.copy(name).join("Contents/MacOS/Claude"))
        .stdin(Stdio::null())
        .spawn()
        .expect("直接执行假 Claude");
    let _helper = world.start_helper(&[]);
    wait_until("助手看到它", Duration::from_secs(5), || {
        world.helper_log().contains("the system did not start it")
    });
    std::thread::sleep(Duration::from_secs(1));
    let still_running = child.try_wait().expect("看子进程的状态").is_none();
    let helper_log = world.helper_log();
    let checked = world.cli(&["check"]);
    let _ = child.kill();
    let _ = child.wait();
    assert!(still_running, "它应该还活着：{helper_log}");
    assert!(!helper_log.contains("Intercepted"), "{helper_log}");
    assert!(checked.ok, "{checked:?}");
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn check_reports_each_sign_that_the_copy_updated_itself() {
    let world = World::new("check");
    let name = "x";
    world.must(&["profile", "create", name]);
    let copy = world.copy(name);

    let clean = world.must(&["check"]);
    assert!(clean.out.contains("No problems found"), "{clean:?}");
    assert!(clean.out.contains("clone recorded as 1.0.0"), "{clean:?}");

    // 信号一：安装器被叫来更新我们的副本。
    // 它的目标是别人（原版在更新）：不算。
    world.arm_installer(&world.original());
    world.must(&["check"]);
    // 目标是我们的副本，而且写在我们克隆之后：告警。
    world.arm_installer(&copy);
    world.check_finds("installer was asked to update this copy");
    let listed = world.must(&["profile", "list"]);
    assert!(listed.out.contains("alerts: 1"), "{listed:?}");
    // 状态文件比我们的克隆还早：那是旧账，重新克隆已经把它盖过去了。
    set_modified(
        &world.installer_state(),
        SystemTime::now() - Duration::from_secs(3600),
    );
    world.must(&["check"]);
    std::fs::remove_file(world.installer_state()).expect("拿掉状态文件");

    // 信号二：副本的版本不是我们克隆的那个。
    set_version(&copy, "9.0.0");
    let changed = world.check_finds("the copy updated itself");
    assert!(
        changed.out.contains("cloned 1.0.0, now 9.0.0"),
        "{changed:?}"
    );
    // 只报告：照样启动，也不把副本降级回去。
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 9.0.0"), "{ran:?}");
    assert!(
        ran.err
            .contains("Warning: Auto-update is no longer blocked: the copy updated itself"),
        "{ran:?}"
    );
    assert!(
        world
            .log(name)
            .contains("Alert: Auto-update is no longer blocked"),
        "{}",
        world.log(name)
    );
    assert!(
        world
            .alerts()
            .contains(&format!("{name}: Auto-update is no longer blocked")),
        "{}",
        world.alerts()
    );
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");
    world.quit(name, running[0].pid);

    // 原版后来超过了它：重新克隆，记录跟着更新，告警消失。
    world.install_original("10.0.0", &[]);
    let ran = world.must(&["launch", name]);
    assert!(ran.out.contains("version 10.0.0"), "{ran:?}");
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");
    world.quit(name, running[0].pid);
    let ran = world.must(&["check"]);
    assert!(ran.out.contains("clone recorded as 10.0.0"), "{ran:?}");

    // 信号三：数据目录里有 Claude 准备安装更新时留下的标记。
    world.leave_update_marker(name, "10.0.0", "11.0.0");
    world.check_finds("pending-update marker in the data folder (10.0.0 → 11.0.0)");
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_marker_left_during_the_run_is_reported_when_claude_exits() {
    let world = World::new("exit-check");
    let name = "x";
    world.must(&["profile", "create", name]);
    let ran = world.must(&["launch", name]);
    assert!(ran.err.is_empty(), "一切正常时不该有警告：{ran:?}");
    let running = world.mains();
    assert_eq!(running.len(), 1, "{running:?}");
    assert!(world.alerts().is_empty(), "{}", world.alerts());

    // Claude 自己发起了“退出并安装”：先留下标记，然后退出。
    world.leave_update_marker(name, "1.0.0", "2.0.0");
    world.quit(name, running[0].pid);
    let log = world.log(name);
    let alert = log
        .find("Alert: Auto-update is no longer blocked: Claude left a pending-update marker in the data folder (1.0.0 → 2.0.0)")
        .unwrap_or_else(|| panic!("退出时应该报出标记：{log}"));
    let ended = log.rfind("guard finished").expect("监护结束");
    assert!(alert < ended, "{log}");
    assert_eq!(world.alerts().matches("pending-update marker").count(), 1);

    // 下次启动时它还在（假 Claude 不会像真的那样自己把标记删掉）：再提醒一次，照样启动。
    let ran = world.must(&["launch", name]);
    assert!(
        ran.err
            .contains("Warning: Auto-update is no longer blocked"),
        "{ran:?}"
    );
    assert_eq!(world.mains().len(), 1);
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_helper_reports_a_problem_once_when_it_appears() {
    let world = World::new("helper-audit");
    let name = "x";
    world.must(&["profile", "create", name]);
    // 每秒检查一次。
    let _helper = world.start_helper(&[("CLAUDE_PROFILES_AUDIT_SECS", "1")]);
    let reported = |world: &World| {
        world
            .alerts()
            .matches("installer was asked to update this copy")
            .count()
    };

    std::thread::sleep(Duration::from_millis(1500));
    assert!(world.alerts().is_empty(), "{}", world.alerts());

    world.arm_installer(&world.copy(name));
    wait_until("助手报出来", Duration::from_secs(5), || {
        reported(&world) == 1
    });
    // 同一个问题一直在，不重复报。
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(reported(&world), 1, "{}", world.alerts());
    assert_eq!(world.helper_log().matches("Alert (x)").count(), 1);
    assert!(
        world
            .log(name)
            .contains("Alert: Auto-update is no longer blocked")
    );

    // 问题没了又出现，算新的一次。
    std::fs::remove_file(world.installer_state()).expect("拿掉状态文件");
    std::thread::sleep(Duration::from_millis(2200));
    world.arm_installer(&world.copy(name));
    wait_until("助手再报一次", Duration::from_secs(5), || {
        reported(&world) == 2
    });
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn only_one_helper_runs_for_a_root() {
    let world = World::new("one-helper");
    let status = world.cli(&["helper", "status"]);
    assert!(
        !status.ok && status.out.contains("not running"),
        "{status:?}"
    );

    let first = world.start_helper(&[]);
    // 第二个发现已经有一个了，自己让开；退出码是 0，launchd 不会因此反复拉起它。
    let second = world.cli_with(&["helper", "run"], &[("CLAUDE_PROFILES_HELPER_SECS", "10")]);
    assert!(second.ok, "{second:?}");
    assert!(
        second
            .err
            .contains("A background helper is already running"),
        "{second:?}"
    );

    let status = world.cli(&["helper", "status"]);
    assert!(status.ok, "{status:?}");
    assert!(
        status
            .out
            .contains(&format!("running, pid {}", first.pid())),
        "{status:?}"
    );
    // 没有装成 launchd 任务：只是手动跑着。
    assert!(status.out.contains("not loaded"), "{status:?}");

    drop(first);
    let status = world.cli(&["helper", "status"]);
    assert!(
        !status.ok && status.out.contains("not running"),
        "{status:?}"
    );
}

// ───────────── 监护跟上应用内重启、界面进程、从 Dock 启动失败的提示、边框 ─────────────

/// 要界面进程的测试带的环境：打开它；不理会屏幕是不是锁着（测试可能正好在锁屏时跑）；每个动作都记日志。
const WITH_UI: [(&str, &str); 3] = [
    ("CLAUDE_PROFILES_UI", "on"),
    ("CLAUDE_PROFILES_UI_TEST_DEAF", "1"),
    ("CLAUDE_PROFILES_UI_VERBOSE", "1"),
];

fn alive(pid: i32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// `ps` 报的可执行文件路径。
fn program_of(pid: i32) -> PathBuf {
    // 不指定语言环境的话，`ps` 会把路径里的中文写成转义的样子。
    let output = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .env("LC_ALL", "en_US.UTF-8")
        .output()
        .expect("运行不了 ps");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
}

/// 窗口服务器眼里的一个窗口（`probe windows <pid>` 的一行）。
#[derive(Debug, Clone, PartialEq)]
struct Window {
    id: u32,
    layer: i32,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    on_screen: bool,
}

impl Window {
    fn same_place_as(&self, other: &Window) -> bool {
        [
            self.x - other.x,
            self.y - other.y,
            self.w - other.w,
            self.h - other.h,
        ]
        .iter()
        .all(|gap| gap.abs() < 0.5)
    }
}

fn parse_windows(text: &str) -> Vec<Window> {
    text.lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("window ")?;
            let field = |key: &str| {
                rest.split_whitespace()
                    .find_map(|part| part.strip_prefix(key)?.strip_prefix('='))
            };
            Some(Window {
                id: field("id")?.parse().ok()?,
                layer: field("layer")?.parse().ok()?,
                x: field("x")?.parse().ok()?,
                y: field("y")?.parse().ok()?,
                w: field("w")?.parse().ok()?,
                h: field("h")?.parse().ok()?,
                on_screen: field("onscreen")? == "1",
            })
        })
        .collect()
}

/// 一场演出的记录：一个按剧本动的测试窗口进程，和一个给它画边框的叠加层进程。
#[derive(Debug)]
struct Show {
    /// 叠加层说的话，一行一条，按先后。
    said: Vec<String>,
    code: Option<i32>,
    /// 从起叠加层到它退出用了多久。
    took: Duration,
    /// 演出期间隔一会儿数一次：叠加层名下有几个窗口（不在屏幕上的也算）。
    counts: Vec<usize>,
    /// 最后一次两边都有窗口时拍下的：测试窗口们、边框们各在哪。
    last: Option<(Vec<Window>, Vec<Window>)>,
}

impl Show {
    /// 以 `prefix` 开头的话有几句。
    fn count(&self, prefix: &str) -> usize {
        self.said
            .iter()
            .filter(|line| line.starts_with(prefix))
            .count()
    }

    /// 第一句含有 `what` 的话是第几句。
    fn position(&self, what: &str) -> usize {
        self.said
            .iter()
            .position(|line| line.contains(what))
            .unwrap_or_else(|| panic!("叠加层没有说过 {what:?}：{:#?}", self.said))
    }

    /// 结束时那行统计里的一项。
    fn tally(&self, key: &str) -> u64 {
        self.said
            .iter()
            .find_map(|line| {
                line.strip_prefix("tally ")?
                    .split_whitespace()
                    .find_map(|part| part.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
            })
            .unwrap_or_else(|| panic!("叠加层的统计里没有 {key}：{:#?}", self.said))
    }

    /// 叠加层做的动作（建、摆、收、排），按先后。
    fn actions(&self) -> Vec<&str> {
        self.said
            .iter()
            .map(String::as_str)
            .filter(|line| {
                ["create ", "place ", "hide ", "raise "]
                    .iter()
                    .any(|verb| line.starts_with(verb))
            })
            .collect()
    }
}

impl World {
    /// 日志里记下的界面进程的 pid，按起来的先后。
    fn ui_pids(&self, name: &str) -> Vec<i32> {
        self.log(name)
            .lines()
            .filter_map(|line| {
                line.split_once("Spawned the UI process (pid ")?
                    .1
                    .split_once(')')?
                    .0
                    .parse()
                    .ok()
            })
            .collect()
    }

    fn windows_of(&self, pid: i32) -> Vec<Window> {
        parse_windows(&self.cli(&["probe", "windows", &pid.to_string()]).out)
    }

    /// 屏幕是不是锁着或者灭着。那时系统会把新开的窗口缩一圈再报上来，边框不可能对得上。
    fn screen_locked(&self) -> bool {
        let state = self.must(&["probe", "session"]).out;
        state.contains("locked=1") || state.contains("display_asleep=1")
    }

    /// 演一场：开测试窗口照 `steps` 动，叠加层带着 `options` 跟它，两边都活 `secs` 秒。
    fn show(&self, secs: u64, steps: &[&str], options: &[&str]) -> Show {
        use std::io::{BufRead, BufReader, Read};

        let lifetime = secs.to_string();
        let mut demo_args = vec!["probe", "test-window", lifetime.as_str()];
        demo_args.extend_from_slice(steps);
        let mut demo = self
            .command(&demo_args, &[])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("起不了测试窗口");
        let mut demo_out = BufReader::new(demo.stdout.take().expect("测试窗口的输出"));
        let mut first = String::new();
        demo_out.read_line(&mut first).expect("读测试窗口的 pid");
        let demo_pid: i32 = first
            .strip_prefix("pid ")
            .and_then(|pid| pid.trim().parse().ok())
            .unwrap_or_else(|| panic!("测试窗口第一行应该是 pid：{first:?}"));

        let target = demo_pid.to_string();
        // 不理会锁屏：测试可能正好在锁屏时跑，那时照规矩边框是不许动的，就没法测了。
        let mut overlay_args = vec![
            "probe",
            "overlay",
            target.as_str(),
            lifetime.as_str(),
            "deaf=on",
        ];
        overlay_args.extend_from_slice(options);
        let begun = Instant::now();
        let overlay = self
            .command(&overlay_args, &[])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("起不了叠加层");
        let overlay_pid = overlay.id() as i32;
        // 两边的输出各用一个线程读走，免得管道满了把它们卡住。
        let demo_reader = std::thread::spawn(move || {
            let mut rest = String::new();
            let _ = demo_out.read_to_string(&mut rest);
            rest
        });
        let overlay_reader = std::thread::spawn(move || {
            let output = overlay.wait_with_output().expect("等叠加层结束");
            (Instant::now(), output)
        });

        let mut counts = Vec::new();
        let mut last = None;
        while !overlay_reader.is_finished() && begun.elapsed() < Duration::from_secs(secs + 6) {
            let borders = self.windows_of(overlay_pid);
            let targets = self.windows_of(demo_pid);
            if overlay_reader.is_finished() {
                break;
            }
            counts.push(borders.len());
            if !borders.is_empty() && !targets.is_empty() {
                last = Some((targets, borders));
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        let (ended, output) = overlay_reader.join().expect("读叠加层输出的线程");
        let _ = demo.wait();
        let _ = demo_reader.join();
        Show {
            said: String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect(),
            code: output.status.code(),
            took: ended.duration_since(begun),
            counts,
            last,
        }
    }
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_claude_that_restarts_itself_is_followed() {
    let world = World::new("relaunch");
    let name = "x";
    // 这个假 Claude 起来 2.5 秒后“应用内重启”一次：老的退出，辅助程序用同样的参数拉起新的。
    world.install_original("1.0.0", &[("relaunch-after-ms", Path::new("2500"))]);
    world.must(&["profile", "create", name]);
    world.must(&["launch", name]);
    let first = world.mains();
    assert_eq!(first.len(), 1, "{first:?}");

    wait_until("监护进程跟上重启", Duration::from_secs(10), || {
        world.log(name).contains("still guarding")
    });
    let second = world.mains();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_ne!(second[0].pid, first[0].pid);
    assert_eq!(Path::new(&second[0].data_dir), world.data_dir(name));
    let log = world.log(name);
    assert!(
        log.contains(&format!(
            "Claude restarted itself (pid {} → {})",
            first[0].pid, second[0].pid
        )),
        "{log}"
    );
    assert!(!log.contains("guard finished"), "{log}");

    // 锁一直在监护进程手里：删不了。
    // （这里不再试“重复启动只激活”：重启出来的假 Claude 是辅助程序直接起的，系统不知道它是这个应用的
    // 实例——真的 Claude 起来后会自己向系统登记，假的没有界面、不会登记——所以 `open` 会另起一个。）
    let refused = world.cli(&["profile", "delete", name]);
    assert!(
        !refused.ok && refused.err.contains("quit it first"),
        "{refused:?}"
    );
    assert_eq!(world.mains(), second);

    // 重启出来的那个退出，监护才结束。
    world.quit(name, second[0].pid);
    let log = world.log(name);
    assert!(
        log.contains(&format!(
            "Claude (pid {}) exited; guard finished",
            second[0].pid
        )),
        "{log}"
    );
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_restart_that_drops_the_flag_is_not_followed() {
    let world = World::new("relaunch-bare");
    let name = "x";
    world.install_original(
        "1.0.0",
        &[
            ("relaunch-after-ms", Path::new("2500")),
            ("relaunch-drops-flag", Path::new("1")),
        ],
    );
    world.must(&["profile", "create", name]);
    world.must(&["launch", name]);
    let first = world.mains();
    assert_eq!(first.len(), 1, "{first:?}");

    wait_until(
        "监护进程发现重启出来的没带参数",
        Duration::from_secs(10),
        || {
            world
                .log(name)
                .contains("Not following it; the guard stops here")
        },
    );
    wait_until("监护结束", Duration::from_secs(5), || {
        world.log(name).contains("guard finished")
    });
    // 那个没带参数的还在跑：它不是这个 profile 了。归后台助手拦（这个测试里没起助手），事后检查看得见。
    let stray = world.mains();
    assert_eq!(stray.len(), 1, "{stray:?}");
    assert_ne!(stray[0].pid, first[0].pid);
    assert_eq!(stray[0].data_dir, "(default)", "{stray:?}");
    world.check_finds("is running without --user-data-dir");
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_ui_process_comes_and_goes_with_claude() {
    let world = World::new("ui-life");
    let name = "界面";
    world.must(&["profile", "create", name]);
    // 菜单栏项关掉：测试不往真的菜单栏上放东西。边框开着，界面进程照样要起。
    let set = world.must(&["profile", "set", name, "menu", "off"]);
    assert!(set.out.contains("menu bar item off"), "{set:?}");
    let shown = world.must(&["profile", "show", name]);
    assert!(
        shown.out.contains("window border on") && shown.out.contains("menu bar item off"),
        "{shown:?}"
    );

    let ran = world.cli_with(&["launch", name], &WITH_UI);
    assert!(ran.ok, "{ran:?}");
    let mains = world.mains();
    assert_eq!(mains.len(), 1, "{mains:?}");
    let claude = mains[0].pid;
    wait_until("界面进程起来", Duration::from_secs(5), || {
        world
            .log(name)
            .contains(&format!("UI process up: following pid {claude}"))
    });
    let uis = world.ui_pids(name);
    assert_eq!(uis.len(), 1, "{}", world.log(name));
    // 它用的是复制到 <root>/ui/<名字> 的那份程序，不在包装应用里。
    let program = world.root().join("ui").join(name);
    assert!(program.is_file());
    assert_eq!(program_of(uis[0]), program);
    assert!(alive(uis[0]));
    // 假 Claude 没有窗口：界面进程一个窗口都不该有。
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(world.windows_of(uis[0]), []);

    // Claude 退出：监护进程叫界面进程收工，它自己走，不用强杀。
    world.quit(name, claude);
    wait_until("界面进程退出", Duration::from_secs(3), || {
        !alive(uis[0])
    });
    let log = world.log(name);
    assert!(log.contains("UI process finished: "), "{log}");
    assert!(!log.contains("did not exit on its own"), "{log}");
    assert!(!log.contains("Created border window number"), "{log}");
    world.assert_nothing_running();

    // 删 profile 时那份程序一起删。
    world.must(&["profile", "delete", name, "--with-data"]);
    assert!(!program.exists());
}

/// 常驻的角色（监护进程、后台助手）都在主程序里。它不许带上 AppKit 那一大家子：
/// 界面的东西全在旁边的 `claude-profiles-ui` 里。
#[test]
fn the_main_program_links_no_ui_frameworks() {
    let linked = |program: &Path| {
        let output = Command::new("/usr/bin/otool")
            .arg("-L")
            .arg(program)
            .output()
            .expect("运行不了 otool");
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let main = linked(Path::new(CLI));
    for framework in [
        "AppKit",
        "Foundation",
        "CoreGraphics",
        "QuartzCore",
        "libobjc",
    ] {
        assert!(
            !main.contains(framework),
            "主程序链接了 {framework}：\n{main}"
        );
    }
    let ui = linked(&Path::new(CLI).with_file_name("claude-profiles-ui"));
    assert!(ui.contains("AppKit"), "界面程序应该链接 AppKit：\n{ui}");
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_ui_process_also_runs_when_started_from_the_wrapper() {
    let world = World::new("ui-wrapper");
    let name = "界面 包装";
    world.must(&["profile", "create", name]);
    world.must(&["profile", "set", name, "menu", "off"]);
    let wrapper = world.wrapper(name);

    // 从 Dock 点开时，监护进程跑的是包装应用里的那份程序（随应用包一起签的名），界面进程跑的是
    // 它复制到包外面的那一份。用命令行启动的那些测试走不到这条路。
    let env: Vec<String> = WITH_UI
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .chain(["CLAUDE_PROFILES_ALERT_SECS=1".to_owned()])
        .collect();
    let open_wrapper = || {
        let mut args: Vec<&std::ffi::OsStr> = Vec::new();
        for pair in &env {
            args.push("--env".as_ref());
            args.push(pair.as_ref());
        }
        args.push(wrapper.as_os_str());
        run("/usr/bin/open", &args);
    };
    open_wrapper();
    wait_until("假 Claude 起来", Duration::from_secs(10), || {
        world.mains().len() == 1
    });
    let claude = world.mains()[0].pid;
    wait_until("界面进程起来", Duration::from_secs(10), || {
        world
            .log(name)
            .contains(&format!("UI process up: following pid {claude}"))
    });
    let uis = world.ui_pids(name);
    assert_eq!(uis.len(), 1, "{}", world.log(name));
    let program = world.root().join("ui").join(name);
    assert_eq!(program_of(uis[0]), program);
    // 起它的监护进程确实是包装应用里的那份程序。日志每行是 `时间 [pid] 内容`。
    let log = world.log(name);
    let guard: i32 = log
        .lines()
        .find(|line| line.contains("Spawned the UI process (pid "))
        .and_then(|line| line.split_once('[')?.1.split_once(']')?.0.parse().ok())
        .expect("日志行里的 pid");
    assert!(
        program_of(guard).starts_with(&wrapper),
        "{:?}",
        program_of(guard)
    );
    // 它活得好好的，假 Claude 没有窗口，它也一个窗口都没有。
    std::thread::sleep(Duration::from_millis(1200));
    assert!(alive(uis[0]), "{}", world.log(name));
    assert_eq!(world.windows_of(uis[0]), []);

    // 界面进程在跑的时候再点一次包装应用：照样只是切到前台，不多起任何东西。
    open_wrapper();
    wait_until("第二次点击被处理", Duration::from_secs(10), || {
        let log = world.log(name);
        log.contains("brought to the front") || log.contains("switching to it failed")
    });
    if world.log(name).contains("switching to it failed") {
        wait_until("提示框自己关掉", Duration::from_secs(10), || {
            world.log(name).contains("Alert closed")
        });
    }
    assert_eq!(world.mains().len(), 1);
    assert_eq!(world.ui_pids(name), uis);
    assert!(alive(uis[0]));

    world.quit(name, claude);
    wait_until("界面进程退出", Duration::from_secs(3), || {
        !alive(uis[0])
    });
    let log = world.log(name);
    assert!(log.contains("UI process finished: "), "{log}");
    assert!(!log.contains("did not exit on its own"), "{log}");
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_ui_starts_when_the_look_is_switched_on_later() {
    let world = World::new("ui-later");
    let name = "x";
    world.must(&["profile", "create", name]);
    for key in ["border", "label", "menu"] {
        world.must(&["profile", "set", name, key, "off"]);
    }
    let ran = world.cli_with(&["launch", name], &WITH_UI);
    assert!(ran.ok, "{ran:?}");
    // 什么都不要显示：界面进程根本不起。
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(world.ui_pids(name), [], "{}", world.log(name));

    // 运行中把边框打开：监护进程隔几秒看一眼设置，这时才起它。
    world.must(&["profile", "set", name, "border", "on"]);
    wait_until("界面进程起来", Duration::from_secs(8), || {
        world.log(name).contains("UI process up")
    });
    let uis = world.ui_pids(name);
    assert_eq!(uis.len(), 1);

    // 坏的设置值不改文件。
    let bad = world.cli(&["profile", "set", name, "width", "99"]);
    assert!(!bad.ok && bad.err.contains("between 1 and 10"), "{bad:?}");
    let bad = world.cli(&["profile", "set", name, "colour", "red"]);
    assert!(
        !bad.ok && bad.err.contains("The ones you can change"),
        "{bad:?}"
    );
    let shown = world.must(&["profile", "show", name]);
    assert!(shown.out.contains("width 3"), "{shown:?}");

    let claude = world.mains()[0].pid;
    world.quit(name, claude);
    wait_until("界面进程退出", Duration::from_secs(3), || {
        !alive(uis[0])
    });
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_ui_process_that_dies_is_restarted_a_few_times() {
    let world = World::new("ui-crash");
    let name = "x";
    world.must(&["profile", "create", name]);
    world.must(&["profile", "set", name, "menu", "off"]);
    let ran = world.cli_with(&["launch", name], &WITH_UI);
    assert!(ran.ok, "{ran:?}");
    let claude = world.mains()[0].pid;

    // 强杀三次，每次都重起；第四次不再起。
    for round in 1..=4 {
        wait_until(
            &format!("第 {round} 个界面进程起来"),
            Duration::from_secs(8),
            || {
                world.ui_pids(name).len() == round
                    && world.log(name).matches("UI process up").count() == round
            },
        );
        let ui = world.ui_pids(name)[round - 1];
        run("/bin/kill", &["-9".as_ref(), ui.to_string().as_ref()]);
        wait_until(
            "监护进程发现它没了",
            Duration::from_secs(3),
            || world.log(name).matches("exited unexpectedly").count() == round,
        );
    }
    let log = world.log(name);
    assert!(log.contains("restarting in 2 seconds (attempt 3)"), "{log}");
    assert!(
        log.contains(
            "it has been restarted 3 times already and will not be started again this run"
        ),
        "{log}"
    );
    std::thread::sleep(Duration::from_millis(2600));
    assert_eq!(world.ui_pids(name).len(), 4, "{}", world.log(name));

    // 界面进程出什么事都不影响 Claude 和监护。
    assert_eq!(world.mains().len(), 1);
    world.quit(name, claude);
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn too_many_windows_turn_the_borders_off_for_this_run() {
    let world = World::new("ui-cap");
    let name = "x";
    world.must(&["profile", "create", name]);
    world.must(&["profile", "set", name, "menu", "off"]);
    // 界面进程起来 0.3 秒后“漏”20 个窗口。
    let mut env = WITH_UI.to_vec();
    env.push(("CLAUDE_PROFILES_UI_TEST_LEAK", "300:20"));
    let ran = world.cli_with(&["launch", name], &env);
    assert!(ran.ok, "{ran:?}");
    let claude = world.mains()[0].pid;

    wait_until(
        "界面进程因为窗口太多退出",
        Duration::from_secs(12),
        || {
            world
                .alerts()
                .contains("went over its window limit, so the window border is off")
        },
    );
    let log = world.log(name);
    assert!(log.contains("over the limit of 4"), "{log}");
    assert!(log.contains("It owns 20 windows"), "{log}");
    let ui = world.ui_pids(name)[0];
    wait_until("界面进程退出", Duration::from_secs(2), || !alive(ui));
    // 它一退出，它名下的窗口一个不剩。
    assert_eq!(world.windows_of(ui), []);
    // 菜单栏项关着，边框又停用了：这次运行里没有界面进程可起。
    std::thread::sleep(Duration::from_millis(3500));
    assert_eq!(world.ui_pids(name).len(), 1, "{}", world.log(name));
    assert_eq!(world.mains().len(), 1);
    world.quit(name, claude);
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_failed_launch_from_the_wrapper_shows_an_alert() {
    let world = World::new("alert");
    let name = "x";
    world.must(&["profile", "create", name]);
    // 副本和原版都拿掉：没有东西可以启动。
    std::fs::remove_dir_all(world.copy(name)).expect("拿掉副本");
    std::fs::remove_dir_all(world.original()).expect("拿掉原版");

    let wrapper = world.wrapper(name);
    run(
        "/usr/bin/open",
        &[
            "--env".as_ref(),
            "CLAUDE_PROFILES_ALERT_SECS=3".as_ref(),
            wrapper.as_os_str(),
        ],
    );
    wait_until("包装应用弹出提示", Duration::from_secs(10), || {
        world.log(name).contains("showing an alert: ")
    });
    let log = world.log(name);
    let line = log
        .lines()
        .find(|line| line.contains("showing an alert: "))
        .expect("刚等到的");
    assert!(
        line.contains("the original can't be used to clone a new one"),
        "{line}"
    );
    // 日志每行是 `时间 [pid] 内容`：弹提示的是包装应用自己的进程。
    let pid: i32 = line
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']')?.0.parse().ok())
        .expect("日志行里的 pid");
    wait_until("提示框的窗口出现", Duration::from_secs(3), || {
        !world.windows_of(pid).is_empty()
    });
    assert!(
        program_of(pid).starts_with(&wrapper),
        "{:?}",
        program_of(pid)
    );
    // 没人点：到时限自己关掉，进程退出，不留窗口。
    wait_until("提示框自己关掉", Duration::from_secs(8), || {
        world
            .log(name)
            .contains("Alert closed: timed out and closed itself")
    });
    wait_until("包装应用的进程退出", Duration::from_secs(3), || !alive(pid));
    assert_eq!(world.windows_of(pid), []);
    world.assert_nothing_running();
}

#[test]
#[ignore = "会在屏幕上开测试窗口，用 --ignored 跑"]
fn a_border_is_made_once_and_follows_its_window() {
    let world = World::new("border-follow");
    // 一步摆、一步改大小、拖着走、拖着拉大、最小化再恢复、隐藏再恢复、再摆一次。
    let show = world.show(
        11,
        &[
            "wait:800",
            "move:300,200",
            "wait:600",
            "size:520,360",
            "wait:600",
            "glide:120,160,400",
            "wait:600",
            "stretch:600,400,400",
            "wait:600",
            "mini",
            "wait:1000",
            "unmini",
            "wait:1000",
            "hide",
            "wait:600",
            "unhide",
            "wait:800",
            "move:200,240",
            "wait:1500",
        ],
        &[],
    );
    assert_eq!(show.code, Some(0), "{show:#?}");
    // 不管目标怎么动，边框窗口只建一次，叠加层名下从头到尾最多一个窗口。
    assert_eq!(show.count("create "), 1, "{:#?}", show.said);
    assert_eq!(show.tally("created"), 1);
    assert_eq!(show.counts.iter().max(), Some(&1), "{:?}", show.counts);
    assert!(show.count("Created border window number") == 1);

    if world.screen_locked() {
        eprintln!("屏幕锁着：边框对不对得齐这一项没有测（只测了“只建一次、窗口数不变”）");
        return;
    }
    assert_eq!(show.tally("given_up"), 0, "{:#?}", show.said);
    // 七次变动之后各摆一次（拖动的过程中是收起来的，停稳了才摆）。
    assert!(show.tally("placed") >= 7, "{:#?}", show.said);
    let (targets, borders) = show.last.clone().expect("演出期间应该拍到过两边的窗口");
    let target = targets
        .iter()
        .find(|window| window.layer == 0 && window.on_screen)
        .expect("测试窗口");
    let border = borders
        .iter()
        .find(|window| window.on_screen)
        .expect("边框窗口");
    assert!(border.same_place_as(target), "{border:?} 对 {target:?}");
    assert_eq!((target.x, target.y), (200.0, 240.0), "{target:?}");
}

#[test]
#[ignore = "会在屏幕上开测试窗口，用 --ignored 跑"]
fn more_windows_than_the_pool_get_no_extra_borders() {
    let world = World::new("border-cap");
    // 一共开 10 个窗口，边框最多 8 个。
    let mut steps = vec!["wait:300"];
    for _ in 0..9 {
        steps.extend(["open", "wait:150"]);
    }
    steps.push("wait:2500");
    let show = world.show(6, &steps, &[]);
    assert_eq!(show.code, Some(0), "{show:#?}");
    assert_eq!(show.count("create "), 8, "{:#?}", show.said);
    assert_eq!(show.counts.iter().max(), Some(&8), "{:?}", show.counts);
    assert!(
        show.said
            .iter()
            .any(|line| line.contains("at most 8 borders")),
        "{:#?}",
        show.said
    );
    // 这句话只说一次，不是每次对账都说。
    assert_eq!(
        show.said
            .iter()
            .filter(|line| line.contains("at most 8 borders"))
            .count(),
        1
    );
}

#[test]
#[ignore = "会在屏幕上开测试窗口，用 --ignored 跑"]
fn leaked_windows_make_the_overlay_quit() {
    let world = World::new("border-leak");
    // 起来 0.4 秒后在池子外面多建 20 个窗口；测试窗口和叠加层本来都要活 12 秒。
    let show = world.show(12, &["wait:11000"], &["leak=400:20"]);
    // 退出码 75：监护进程看到它就知道边框要停用。
    assert_eq!(show.code, Some(75), "{show:#?}");
    assert!(
        show.said
            .iter()
            .any(|line| line.contains("It owns 21 windows, over the limit of 5")),
        "{:#?}",
        show.said
    );
    // 每 5 秒全数一遍窗口，所以最迟 5 秒多一点就发现了，远不到 12 秒。
    assert!(show.took < Duration::from_secs(8), "{:?}", show.took);
    assert!(show.counts.contains(&21), "{:?}", show.counts);
}

#[test]
#[ignore = "会在屏幕上开测试窗口，用 --ignored 跑"]
fn nothing_is_touched_while_paused_and_one_alignment_follows() {
    let world = World::new("border-pause");
    // 叠加层 1.5 秒时暂停、4.5 秒时恢复（模拟睡眠、锁屏）；测试窗口在暂停期间动了两次。
    let show = world.show(
        8,
        &[
            "wait:2500",
            "move:400,300",
            "wait:300",
            "size:500,300",
            "wait:4000",
        ],
        &["pause=1500:3000"],
    );
    assert_eq!(show.code, Some(0), "{show:#?}");
    let paused = show.position("Paused (test pause)");
    let resumed = show.position("Resumed (test pause ended)");
    assert!(paused < resumed);
    let during: Vec<&String> = show.said[paused..resumed]
        .iter()
        .filter(|line| {
            ["create ", "place ", "hide ", "raise "]
                .iter()
                .any(|verb| line.starts_with(verb))
        })
        .collect();
    assert_eq!(during, Vec::<&String>::new(), "暂停期间不许碰窗口");
    assert_eq!(show.tally("created"), 1);
    assert_eq!(show.counts.iter().max(), Some(&1), "{:?}", show.counts);

    if world.screen_locked() {
        eprintln!("屏幕锁着：恢复之后“只对齐一次”这一项没有测（只测了暂停期间什么都不做）");
        return;
    }
    // 暂停之前摆过一次；恢复之后窗口已经在新位置，只摆一次就对上。
    let after: Vec<&str> = show.said[resumed..]
        .iter()
        .map(String::as_str)
        .filter(|line| show.actions().contains(line))
        .collect();
    let placed: Vec<&&str> = after
        .iter()
        .filter(|line| line.starts_with("place "))
        .collect();
    assert_eq!(placed.len(), 1, "{after:?}");
    assert!(placed[0].contains("at=500x300@400,300"), "{placed:?}");
    assert_eq!(show.tally("given_up"), 0);
}

// ───────────── 链接路由 ─────────────

const UI: &str = env!("CARGO_BIN_EXE_claude-profiles-ui");

impl World {
    /// 把假的原版换成会收链接的（之后建的 profile 的副本也都会收）。
    fn accept_urls(&self) {
        self.install_original("1.0.0", &[("accept-urls", &self.dir.join("bare"))]);
    }

    /// 某个 profile 的假 Claude 收到过的链接。
    fn urls(&self, name: &str) -> Vec<String> {
        Self::lines(&self.data_dir(name).join("fake-claude.urls"))
    }

    /// 没带数据目录参数的假 Claude（“原版”）收到过的链接。
    fn bare_urls(&self) -> Vec<String> {
        Self::lines(&self.dir.join("bare/bare.urls"))
    }

    fn lines(file: &Path) -> Vec<String> {
        std::fs::read_to_string(file)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn router_log(&self) -> String {
        std::fs::read_to_string(self.root().join("router.log")).unwrap_or_default()
    }

    /// 关掉一个 profile 的边框、名字标签、菜单栏项：这样它不管怎么被启动都不会起界面进程。
    fn plain_look(&self, name: &str) {
        for key in ["border", "label", "menu"] {
            self.must(&["profile", "set", name, key, "off"]);
        }
    }

    fn launch_and_confirm(&self, name: &str, env: &[(&str, &str)]) -> Main {
        let ran = self.cli_with(&["launch", name], env);
        assert!(ran.ok, "{ran:?}");
        wait_until(
            "监护进程确认数据目录",
            Duration::from_secs(10),
            || {
                self.mains()
                    .iter()
                    .any(|main| Path::new(&main.data_dir) == self.data_dir(name))
                    && self.log(name).contains("data folder confirmed")
            },
        );
        self.mains()
            .into_iter()
            .find(|main| Path::new(&main.data_dir) == self.data_dir(name))
            .expect("刚才还在")
    }

    /// 系统现在把这个协议交给谁（应用包的路径，没有就是 `-`）。只问不改。
    fn handler_of(&self, scheme: &str) -> String {
        let output = Command::new(UI)
            .args(["links", "handler", scheme])
            .output()
            .expect("运行不了界面程序");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_link_reaches_the_right_profile() {
    let world = World::new("route");
    world.accept_urls();
    let scheme = [("CLAUDE_PROFILES_SCHEME", "cp-e2e")];
    for name in ["甲", "乙"] {
        world.must(&["profile", "create", name]);
    }

    // 一个冒名的：文件名也叫 Claude，但既不是原版也不是我们的副本，签名也对不上。它不算去处。
    let impostor = world.dir.join("Impostor.app");
    run(
        "/bin/cp",
        &[
            "-R".as_ref(),
            world.original().as_os_str(),
            impostor.as_os_str(),
        ],
    );
    world.open_bare(&impostor);
    wait_until("冒名的起来", Duration::from_secs(10), || {
        world.mains().len() == 1
    });
    let impostor_pid = world.mains()[0].pid;

    // 我们的只有一个在跑：直接给它，不问。
    let first = world.launch_and_confirm("甲", &[]);
    let one = "cp-e2e://login/callback?code=SECRET-ONE";
    let ran = world.cli_with(&["route", one], &scheme);
    assert!(ran.ok, "{ran:?}");
    wait_until("甲收到链接", Duration::from_secs(5), || {
        world.urls("甲") == [one]
    });

    // 两个都在跑：要问。测试里用钩子替人回答。
    let second = world.launch_and_confirm("乙", &[]);
    let answered = |answer: &'static str| {
        let mut env = scheme.to_vec();
        env.push(("CLAUDE_PROFILES_ROUTE_ANSWER", answer));
        env
    };
    let two = "cp-e2e://to-b#frag";
    assert!(world.cli_with(&["route", two], &answered("乙")).ok);
    wait_until("乙收到链接", Duration::from_secs(5), || {
        world.urls("乙") == [two]
    });
    let three = "cp-e2e://to-a";
    assert!(world.cli_with(&["route", three], &answered("甲")).ok);
    wait_until("甲收到第二条", Duration::from_secs(5), || {
        world.urls("甲") == [one, three]
    });

    // 真的弹出那个框，没人答，到时限自己关：谁都不给。
    let mut unanswered = scheme.to_vec();
    unanswered.push(("CLAUDE_PROFILES_ALERT_SECS", "1"));
    let ran = world.cli_with(&["route", "cp-e2e://nobody"], &unanswered);
    assert!(!ran.ok, "{ran:?}");
    // 答了一个不存在的、不是我们管的协议：也都不给。
    assert!(!world.cli_with(&["route", "cp-e2e://x"], &answered("丙")).ok);
    assert!(
        !world
            .cli_with(&["route", "https://example.com/"], &scheme)
            .ok
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(world.urls("甲"), [one, three]);
    assert_eq!(world.urls("乙"), [two]);

    // 日志里有每一条的去向，但没有链接里的参数。
    let log = world.router_log();
    assert!(
        log.contains("cp-e2e://login/callback?… → 甲 (running)"),
        "{log}"
    );
    assert!(log.contains("cp-e2e://to-b#… → 乙 (running)"), "{log}");
    assert_eq!(log.matches("nothing was chosen").count(), 2, "{log}");
    assert!(log.contains("not forwarded"), "{log}");
    assert!(!log.contains("SECRET"), "{log}");
    // 冒名的那个一条都没收到，日志里说了为什么不算它。
    assert_eq!(world.bare_urls(), Vec::<String>::new());
    assert!(
        log.contains(&format!("Not treating pid {impostor_pid}")),
        "{log}"
    );
    world.kill(impostor_pid);

    world.quit("甲", first.pid);
    world.quit("乙", second.pid);
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn a_link_starts_something_when_nothing_is_running() {
    let world = World::new("route-cold");
    world.accept_urls();
    let scheme = [("CLAUDE_PROFILES_SCHEME", "cp-e2e")];

    // 一个 profile 都没有：交给原版（它没在跑，系统会把它起来）。
    let bare = "cp-e2e://for-the-original";
    let ran = world.cli_with(&["route", bare], &scheme);
    assert!(ran.ok, "{ran:?}");
    wait_until("原版收到链接", Duration::from_secs(10), || {
        world.bare_urls() == [bare]
    });
    for main in world.mains() {
        world.kill(main.pid);
    }
    wait_until("原版退出", Duration::from_secs(5), || {
        world.mains().is_empty()
    });

    // 只有一个 profile、没在跑：经它的包装应用把它起来（和点 Dock 图标一样，有监护进程），再把链接给它。
    let name = "独一个";
    world.must(&["profile", "create", name]);
    world.plain_look(name);
    let url = "cp-e2e://wake-up?x=1";
    let ran = world.cli_with(&["route", url], &scheme);
    assert!(ran.ok, "{ran:?}");
    wait_until("它收到链接", Duration::from_secs(5), || {
        world.urls(name) == [url]
    });
    let main = world.runs_properly(name).expect("应该是经监护进程起来的");
    assert!(world.log(name).contains("data folder confirmed"));
    assert!(
        world
            .router_log()
            .contains("cp-e2e://wake-up?… → 独一个 (started it first)"),
        "{}",
        world.router_log()
    );
    // 没有多起一个。
    assert_eq!(world.mains().len(), 1);

    world.quit(name, main.pid);
    world.assert_nothing_running();
}

#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_system_hands_links_to_the_router_and_the_guard_takes_them_back() {
    let world = World::with_apps_in_target("route-system");
    world.accept_urls();
    // 每次跑用一个自己的协议名：真的 claude:// 由谁处理，这个测试看都不看。
    let scheme = format!("cp-e2e-{}", std::process::id());
    let env = [("CLAUDE_PROFILES_SCHEME", scheme.as_str())];
    assert_eq!(world.handler_of(&scheme), "-");

    let name = "系统";
    world.must(&["profile", "create", name]);
    world.plain_look(name);
    let ran = world.cli_with(&["router", "install"], &env);
    // 这个协议只有路由一家声明：一登记系统就已经交给它了。
    assert!(ran.ok && ran.out.contains("go to it"), "{ran:?}");
    let router = world.apps().join("Claude Profiles Router.app");
    assert_eq!(world.handler_of(&scheme), router.to_string_lossy());
    // 系统起路由的时候带不上测试的环境变量，“只看测试目录”这一条写进它的包里（写完重新签名）。
    std::fs::write(
        router.join("Contents/Resources/test-scope"),
        world.dir.as_os_str().as_encoded_bytes(),
    )
    .expect("写范围");
    run(
        "/usr/bin/codesign",
        &[
            "--force".as_ref(),
            "--sign".as_ref(),
            "-".as_ref(),
            router.as_os_str(),
        ],
    );
    let status = world.cli_with(&["router", "status"], &env);
    assert!(status.out.contains("now goes to the router"), "{status:?}");

    // 像点了一条链接那样：交给系统，系统起路由，路由递给在跑的那个。
    let main = world.launch_and_confirm(name, &[]);
    let url = format!("{scheme}://from-the-system?code=SECRET");
    run("/usr/bin/open", &[url.as_ref()]);
    wait_until("链接经路由到了", Duration::from_secs(10), || {
        world.urls(name) == [url.clone()]
    });
    assert!(!world.router_log().contains("SECRET"));
    world.quit(name, main.pid);

    // 有别的应用把协议拿走了（真 Claude 每次启动都这么干）。
    let thief = world.apps().join("Thief.app");
    std::fs::create_dir_all(thief.join("Contents/MacOS")).expect("建目录");
    std::fs::copy(fake_claude(), thief.join("Contents/MacOS/Claude")).expect("放程序");
    std::fs::write(
        thief.join("Contents/Info.plist"),
        info_plist("1.0.0")
            .replace("test.fake-claude", "test.thief")
            .replace(
                "<key>LSUIElement</key>",
                &format!(
                    "<key>CFBundleURLTypes</key><array><dict><key>CFBundleURLSchemes</key><array><string>{scheme}</string></array></dict></array>\n\t<key>LSUIElement</key>"
                ),
            ),
    )
    .expect("写 Info.plist");
    run(LSREGISTER, &["-f".as_ref(), thief.as_os_str()]);
    let stolen = Command::new(UI)
        .args(["links", "claim", &scheme])
        .arg(&thief)
        .output()
        .expect("运行不了界面程序");
    assert!(stolen.status.success(), "{stolen:?}");
    assert_eq!(world.handler_of(&scheme), thief.to_string_lossy());

    // 再启动：监护进程在它起来之后把协议拿回来交给路由。
    let main = world.launch_and_confirm(name, &[("CLAUDE_PROFILES_RECLAIM_SECS", "1,3")]);
    wait_until(
        "监护进程把链接拿回来",
        Duration::from_secs(10),
        || world.log(name).contains("links taken back for the router"),
    );
    assert_eq!(world.handler_of(&scheme), router.to_string_lossy());
    assert!(world.log(name).contains("Thief.app"), "{}", world.log(name));
    // 第二次看的时候还在手里：不再记。
    std::thread::sleep(Duration::from_millis(3500));
    assert_eq!(world.log(name).matches("taken back").count(), 1);
    world.quit(name, main.pid);

    // 卸掉：路由应用没了，系统不再把链接交给它。
    let ran = world.cli_with(&["router", "uninstall"], &env);
    assert!(ran.ok && ran.out.contains("Deleted"), "{ran:?}");
    assert!(!router.exists());
    assert_ne!(world.handler_of(&scheme), router.to_string_lossy());
    run(LSREGISTER, &["-u".as_ref(), thief.as_os_str()]);
    std::fs::remove_dir_all(&thief).expect("删掉那个应用");
    wait_until("系统忘掉这个协议", Duration::from_secs(5), || {
        world.handler_of(&scheme) == "-"
    });
    world.assert_nothing_running();
}

/// 弹出真的选择框，走按钮自己的点击动作：按钮次序（默认的排第一）、下拉列表的下标、取消，都要对得上。
#[test]
#[ignore]
fn the_real_chooser_delivers_what_was_pressed() {
    let world = World::new("press");
    world.accept_urls();
    let names = ["甲", "乙", "丙", "丁"];
    for name in names {
        world.must(&["profile", "create", name]);
        world.plain_look(name);
    }
    let pressed = |label: &str, url: &str| {
        let answer = format!("press:{label}");
        world.cli_with(
            &["route", url],
            &[
                ("CLAUDE_PROFILES_SCHEME", "cp-e2e"),
                ("CLAUDE_PROFILES_ROUTE_ANSWER", &answer),
                ("CLAUDE_PROFILES_ALERT_SECS", "8"),
            ],
        )
    };

    // 两个在跑：一人一个按钮。两个都按一遍，其中必有一个不是默认的。
    world.launch_and_confirm("甲", &[]);
    world.launch_and_confirm("乙", &[]);
    assert!(pressed("甲", "cp-e2e://b1").ok);
    assert!(pressed("乙", "cp-e2e://b2").ok);
    assert!(!pressed("Cancel", "cp-e2e://b3").ok);
    wait_until("按钮选的都送到", Duration::from_secs(5), || {
        world.urls("甲") == ["cp-e2e://b1"] && world.urls("乙") == ["cp-e2e://b2"]
    });

    // 四个在跑：下拉列表加“打开”。
    world.launch_and_confirm("丙", &[]);
    world.launch_and_confirm("丁", &[]);
    for (name, url) in [
        ("丁", "cp-e2e://p1"),
        ("甲", "cp-e2e://p2"),
        ("丙", "cp-e2e://p3"),
    ] {
        let ran = pressed(name, url);
        assert!(ran.ok, "{name}: {ran:?}");
    }
    assert!(!pressed("Cancel", "cp-e2e://p4").ok);
    wait_until("列表选的都送到", Duration::from_secs(5), || {
        world.urls("甲") == ["cp-e2e://b1", "cp-e2e://p2"]
            && world.urls("乙") == ["cp-e2e://b2"]
            && world.urls("丙") == ["cp-e2e://p3"]
            && world.urls("丁") == ["cp-e2e://p1"]
    });
    assert_eq!(
        world.router_log().matches("nothing was chosen").count(),
        2,
        "{}",
        world.router_log()
    );
}

/// 管理界面：真的把窗口开出来，照着步骤点真的按钮，看磁盘和进程表上的结果。
#[test]
#[ignore = "会经 LaunchServices 真的启动进程，用 --ignored 跑"]
fn the_manager_window_creates_restyles_opens_and_deletes() {
    let world = World::new("manager");
    let installed = world.must(&["manager", "install"]);
    assert!(
        installed.out.contains("Claude Profiles.app"),
        "{installed:?}"
    );
    let program = world
        .apps()
        .join("Claude Profiles.app/Contents/MacOS/manager");
    assert!(program.is_file());
    // 管理界面的应用包不算 profile。
    assert!(
        world
            .must(&["profile", "list"])
            .out
            .contains("No profiles yet")
    );

    // 直接跑应用包里的主程序（不经 LaunchServices），带着测试世界的那套环境：它叫的命令行会继承下去。
    let drive = |script: &str, secs: &str| {
        let mut command = Command::new(&program);
        for (key, value) in world.command(&[], &[]).get_envs() {
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        let output = command
            .env("CLAUDE_PROFILES_MANAGER_SCRIPT", script)
            .env("CLAUDE_PROFILES_MANAGER_SECS", secs)
            .output()
            .expect("运行不了管理界面");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stderr).into_owned()
    };

    // 建一个；名字不合法的和重名的都被挡下；改颜色、关名字标签；启动。
    let said = drive(
        "create:甲,wait,wait,create:甲,create:a/b,label,color:3,primary,wait,wait,wait",
        "14",
    );
    assert!(said.contains("That name is taken"), "{said}");
    assert!(said.contains("That name won't work"), "{said}");
    assert!(
        world
            .wrapper("甲")
            .join("Contents/MacOS/launcher")
            .is_file()
    );
    let look = world.must(&["profile", "show", "甲"]).out;
    assert!(
        look.contains("#d9a441") && look.contains("name label off"),
        "{look}"
    );
    assert!(look.contains("window border on"), "{look}");
    let main = world.runs_properly("甲").expect("管理界面启动了它");

    // 在运行的时候删不掉。
    let said = drive("select:甲,delete,wait,wait", "5");
    assert!(said.contains("didn't work"), "{said}");
    assert!(world.wrapper("甲").exists());

    world.quit("甲", main.pid);
    drive("select:甲,delete,wait,wait", "5");
    // 剩下的只有管理界面自己的应用包。
    assert_eq!(world.profile_names(), ["Claude Profiles"]);
    world.assert_nothing_running();

    world.must(&["manager", "uninstall"]);
    assert!(world.profile_names().is_empty());
}
