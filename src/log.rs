//! 每个 profile 一个日志文件：`<root>/logs/<名字>.log`；另有后台助手的日志和全局的告警记录。
//! 监护进程和后台助手没有终端也没有窗口，出了什么事只能记在这里。

use std::fmt::Display;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::ffi;
use crate::profile::Places;
use crate::tools;

pub struct Log {
    path: PathBuf,
}

impl Log {
    pub fn for_profile(places: &Places, name: &str) -> Self {
        Self {
            path: places.root.join("logs").join(format!("{name}.log")),
        }
    }

    /// 全局的告警记录：`<root>/alerts.log`。事后检查发现的问题都在这里留一行。
    /// 放在根目录而不是 `logs/` 里，免得和某个恰好叫 alerts 的 profile 的日志撞名。
    pub fn alerts(places: &Places) -> Self {
        Self {
            path: places.root.join("alerts.log"),
        }
    }

    /// 链接路由的日志：`<root>/router.log`。只记去掉了参数的链接。
    pub fn router(places: &Places) -> Self {
        Self {
            path: places.root.join("router.log"),
        }
    }

    /// 后台助手的日志：`<root>/helper.log`。
    pub fn helper(places: &Places) -> Self {
        Self {
            path: places.root.join("helper.log"),
        }
    }

    /// 直接指着一个日志文件。界面程序替别人弹提示框的时候，只知道该往哪个文件里记。
    // 只有界面程序（`claude-profiles-ui`）用到。
    #[allow(dead_code)]
    pub fn at(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 以追加方式打开日志文件。监护进程的标准错误也接到这里，万一它 panic，话不会丢。
    pub fn open(&self) -> io::Result<File> {
        if let Some(dir) = self.path.parent() {
            tools::private_dir(dir)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
    }

    /// 追加一行。写不了日志不算错：不能因为记不了日志就不启动。
    pub fn line(&self, text: impl Display) {
        if let Ok(mut file) = self.open() {
            let _ = writeln!(
                file,
                "{} [{}] {text}",
                ffi::local_time(),
                std::process::id()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn lines_are_appended_with_time_and_pid() {
        let dir = TestDir::new("log");
        let places = Places::new(
            dir.path().to_owned(),
            dir.path().join("Original.app"),
            dir.path().join("apps"),
        );
        let log = Log::for_profile(&places, "工作1");
        log.line("第一行");
        log.line(format_args!("第 {} 行", 2));
        let text = std::fs::read_to_string(log.path()).expect("读日志");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(&format!("[{}] 第一行", std::process::id())));
        assert!(lines[1].ends_with("第 2 行"));
        assert!(log.path().ends_with("logs/工作1.log"));
    }
}
