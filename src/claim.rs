//! 查、改“某个协议由哪个应用处理”。这个程序自己不带 AppKit，所以是起旁边的界面程序去问、去改，
//! 它做完就退出。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::tools;

/// 等界面程序答复最多这么久。它自己等系统的时限比这个短。
const LIMIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(20);

/// 接管的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claimed {
    /// 本来就是它。
    Kept,
    /// 改成它了；之前是这个应用（`None`：之前没有人处理）。
    Took(Option<PathBuf>),
}

/// 系统现在把这个协议交给谁。只问不改。
pub fn handler(scheme: &str) -> Result<Option<PathBuf>, String> {
    Ok(parse_handler(&ask(&["links", "handler", scheme])?))
}

/// 让系统以后把这个协议交给 `app`。已经是它了就什么都不改。
pub fn claim(scheme: &str, app: &Path) -> Result<Claimed, String> {
    let app = app
        .to_str()
        .ok_or_else(|| format!("{} is not valid UTF-8", app.display()))?;
    let answer = ask(&["links", "claim", scheme, app])?;
    parse_claim(&answer)
        .ok_or_else(|| format!("Can't make sense of the UI program's answer: {answer:?}"))
}

fn parse_handler(answer: &str) -> Option<PathBuf> {
    match answer.trim() {
        "" | "-" => None,
        path => Some(PathBuf::from(path)),
    }
}

fn parse_claim(answer: &str) -> Option<Claimed> {
    let answer = answer.trim();
    if answer == "kept" {
        return Some(Claimed::Kept);
    }
    answer
        .strip_prefix("took ")
        .map(|before| Claimed::Took(parse_handler(before)))
}

/// 起界面程序，拿它打印的东西。到时限还没完就结束它。
fn ask(args: &[&str]) -> Result<String, String> {
    let program = tools::ui_program()?;
    let mut child = Command::new(&program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Can't start {}: {e}", program.display()))?;
    let begun = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if begun.elapsed() < LIMIT => std::thread::sleep(POLL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "The UI program did not answer within {} seconds",
                    LIMIT.as_secs()
                ));
            }
            Err(e) => return Err(format!("Can't wait for the UI program: {e}")),
        }
    };
    // 输出只有一两行，远小于管道的容量，等它退出之后再读不会卡住。
    let read = |pipe: Option<&mut dyn Read>| {
        let mut text = String::new();
        if let Some(pipe) = pipe {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    };
    let out = read(child.stdout.as_mut().map(|pipe| pipe as &mut dyn Read));
    if status.success() {
        Ok(out)
    } else {
        let err = read(child.stderr.as_mut().map(|pipe| pipe as &mut dyn Read));
        Err(err.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_understood() {
        assert_eq!(
            parse_handler("/a b/X.app\n"),
            Some(PathBuf::from("/a b/X.app"))
        );
        assert_eq!(parse_handler("-\n"), None);
        assert_eq!(parse_claim("kept\n"), Some(Claimed::Kept));
        assert_eq!(parse_claim("took -\n"), Some(Claimed::Took(None)));
        assert_eq!(
            parse_claim("took /Applications/Claude.app\n"),
            Some(Claimed::Took(Some(PathBuf::from(
                "/Applications/Claude.app"
            ))))
        );
        assert_eq!(parse_claim("what\n"), None);
    }
}
