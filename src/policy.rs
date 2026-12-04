//! 关闭一个 profile 的自更新。
//!
//! Claude 会读“数据目录 + `-3p`”下面 `configLibrary` 里的本地配置：
//! `_meta.json` 的 `appliedId` 指向同目录的 `<appliedId>.json`，后者里的 `disableAutoUpdates`
//! 让 updater 在启动时就停下。两个文件的内容是固定的，所以核对就是逐字节比较，不需要解析 JSON。

use std::io;
use std::path::Path;

/// Claude 要求 `appliedId` 是 36 个小写十六进制字符或连字符。值本身没有含义，固定一个即可。
const APPLIED_ID: &str = "c1a0de00-0000-4000-8000-000000000001";

const CONFIG: &str = "{\"disableAutoUpdates\":true}\n";

fn meta() -> String {
    format!("{{\"appliedId\":\"{APPLIED_ID}\"}}\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ensured {
    /// 两个文件都在，内容也对。
    AlreadyInPlace,
    /// 缺了或者内容不对，已经重写。
    Written,
}

/// 保证 `dir`（某个 profile 的 `…-3p/configLibrary`）里的配置是关闭自更新的那一份。
pub fn ensure(dir: &Path) -> io::Result<Ensured> {
    let wanted = [
        (dir.join("_meta.json"), meta()),
        (dir.join(format!("{APPLIED_ID}.json")), CONFIG.to_owned()),
    ];
    let in_place = wanted
        .iter()
        .all(|(path, text)| std::fs::read_to_string(path).is_ok_and(|have| have == *text));
    if in_place {
        return Ok(Ensured::AlreadyInPlace);
    }
    std::fs::create_dir_all(dir)?;
    // 先写配置本体，再写指向它的 `_meta.json`：任何时刻 `_meta.json` 指向的文件都是完整的。
    for (path, text) in wanted.iter().rev() {
        let temporary = path.with_extension("tmp");
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, path)?;
    }
    Ok(Ensured::Written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    #[test]
    fn applied_id_has_the_shape_claude_accepts() {
        assert_eq!(APPLIED_ID.len(), 36);
        assert!(
            APPLIED_ID
                .bytes()
                .all(|b| b == b'-' || b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
    }

    #[test]
    fn files_are_written_once_and_then_left_alone() {
        let dir = TestDir::new("policy-write");
        let library = dir.path().join("Claude-x-3p/configLibrary");
        assert_eq!(ensure(&library).expect("写配置"), Ensured::Written);
        assert_eq!(
            std::fs::read_to_string(library.join("_meta.json")).expect("读 _meta.json"),
            "{\"appliedId\":\"c1a0de00-0000-4000-8000-000000000001\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(library.join(format!("{APPLIED_ID}.json"))).expect("读配置"),
            "{\"disableAutoUpdates\":true}\n"
        );
        assert_eq!(ensure(&library).expect("再核对"), Ensured::AlreadyInPlace);
        let leftovers = std::fs::read_dir(&library).expect("列目录").count();
        assert_eq!(leftovers, 2, "不该留下临时文件");
    }

    #[test]
    fn a_tampered_or_missing_file_is_rewritten() {
        let dir = TestDir::new("policy-repair");
        let library = dir.path().join("configLibrary");
        ensure(&library).expect("写配置");

        std::fs::write(library.join("_meta.json"), "{\"appliedId\":\"other\"}").expect("改文件");
        assert_eq!(ensure(&library).expect("修复"), Ensured::Written);
        assert_eq!(ensure(&library).expect("再核对"), Ensured::AlreadyInPlace);

        std::fs::remove_file(library.join(format!("{APPLIED_ID}.json"))).expect("删文件");
        assert_eq!(ensure(&library).expect("修复"), Ensured::Written);
        assert_eq!(ensure(&library).expect("再核对"), Ensured::AlreadyInPlace);
    }
}
