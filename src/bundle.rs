//! 读应用包的版本号。只读，不改任何东西。

use std::cmp::Ordering;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// 形如 `18.19841.1` 的版本号，按数值逐段比较，缺的段当 0。
#[derive(Debug, Clone)]
pub struct Version(Vec<u64>);

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = Vec::new();
        for part in text.trim().split('.') {
            // 只认纯数字；`str::parse` 自己会接受前导加号。
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            parts.push(part.parse().ok()?);
        }
        Some(Self(parts))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let len = self.0.len().max(other.0.len());
        for i in 0..len {
            let a = self.0.get(i).copied().unwrap_or(0);
            let b = other.0.get(i).copied().unwrap_or(0);
            match a.cmp(&b) {
                Ordering::Equal => continue,
                unequal => return unequal,
            }
        }
        Ordering::Equal
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, part) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, ".")?;
            }
            write!(f, "{part}")?;
        }
        Ok(())
    }
}

/// 某个位置上的应用包现在是什么情况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bundle {
    /// 那个位置上什么都没有。原版正在被安装器替换的一瞬间也会是这样。
    Missing,
    /// 有东西，但读不出版本号（包不完整，或者 `Info.plist` 不是文本格式）。
    Unreadable,
    Present(Version),
}

impl Bundle {
    /// 读 `<app>/Contents/Info.plist` 里的 `CFBundleShortVersionString`。
    pub fn read(app: &Path) -> Self {
        match std::fs::read(app.join("Contents/Info.plist")) {
            Ok(bytes) => match version_from_plist(&bytes) {
                Some(version) => Self::Present(version),
                None => Self::Unreadable,
            },
            Err(_) => match std::fs::symlink_metadata(app) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Self::Missing,
                _ => Self::Unreadable,
            },
        }
    }
}

impl fmt::Display for Bundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "missing"),
            Self::Unreadable => write!(f, "present, but its version can't be read"),
            Self::Present(version) => write!(f, "version {version}"),
        }
    }
}

/// 原版用的图标文件（`CFBundleIconFile` 指的那个 `.icns`），给包装应用借用。取不到就没有。
pub fn icon_file(app: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(app.join("Contents/Info.plist")).ok()?;
    let name = plist_string(std::str::from_utf8(&bytes).ok()?, "CFBundleIconFile")?;
    // 这个键里只该是个文件名；带路径分隔符的不认，免得读到包外面去。
    if name.is_empty() || name.contains('/') {
        return None;
    }
    let resources = app.join("Contents/Resources");
    [name.to_owned(), format!("{name}.icns")]
        .into_iter()
        .map(|file| resources.join(file))
        .find(|path| path.is_file())
}

/// 从文本格式的 plist 里取版本号。二进制格式的 plist 在这里取不到，算读不出。
fn version_from_plist(bytes: &[u8]) -> Option<Version> {
    Version::parse(plist_string(
        std::str::from_utf8(bytes).ok()?,
        "CFBundleShortVersionString",
    )?)
}

/// 文本格式 plist 里某个键后面紧跟的 `<string>` 值。
fn plist_string<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let (_, after_key) = text.split_once(&format!("<key>{key}</key>"))?;
    let value = after_key.trim_start().strip_prefix("<string>")?;
    let (value, _) = value.split_once("</string>")?;
    Some(value.trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdir::TestDir;

    fn v(text: &str) -> Version {
        Version::parse(text).expect("测试里的版本号写错了")
    }

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert!(v("18.19841.1") > v("7.37095.0"));
        assert!(v("1.10.0") > v("1.9.9"));
        assert_eq!(v("1.2"), v("1.2.0"));
        assert!(v("1.2.1") > v("1.2"));
        assert_eq!(v("18.19841.1").to_string(), "18.19841.1");
    }

    #[test]
    fn malformed_versions_are_rejected() {
        for text in ["", "1..2", "1.x", "+1.2", "1.2-beta", "1. 2"] {
            assert!(Version::parse(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn version_is_read_from_a_text_plist() {
        let plist = b"<plist><dict>\n<key>CFBundleName</key><string>Claude</string>\n\
            <key>CFBundleShortVersionString</key>\n\t<string>18.19841.1</string>\n\
            <key>CFBundleVersion</key><string>999</string></dict></plist>";
        assert_eq!(version_from_plist(plist), Some(v("18.19841.1")));
    }

    #[test]
    fn other_plists_yield_nothing() {
        assert_eq!(version_from_plist(b"bplist00\xd1\x01\x02\xff\xfe"), None);
        assert_eq!(version_from_plist(b"<plist><dict></dict></plist>"), None);
        assert_eq!(
            version_from_plist(b"<key>CFBundleShortVersionString</key><integer>3</integer>"),
            None
        );
    }

    #[test]
    fn bundle_states_on_disk() {
        let dir = TestDir::new("bundle-states");
        let app = dir.path().join("X.app");
        assert_eq!(Bundle::read(&app), Bundle::Missing);

        std::fs::create_dir_all(app.join("Contents")).expect("建目录");
        assert_eq!(Bundle::read(&app), Bundle::Unreadable);

        dir.fake_app("X.app", "7.37095.0");
        assert_eq!(Bundle::read(&app), Bundle::Present(v("7.37095.0")));
    }

    #[test]
    fn icon_is_found_with_or_without_extension() {
        let dir = TestDir::new("bundle-icon");
        let app = dir.fake_app("X.app", "1.0.0");
        assert_eq!(icon_file(&app), None);

        let plist = app.join("Contents/Info.plist");
        let resources = app.join("Contents/Resources");
        std::fs::create_dir_all(&resources).expect("建目录");
        std::fs::write(resources.join("electron.icns"), "icns").expect("写图标");
        for name in ["electron", "electron.icns"] {
            std::fs::write(
                &plist,
                format!("<key>CFBundleIconFile</key>\n<string>{name}</string>"),
            )
            .expect("写 plist");
            assert_eq!(icon_file(&app), Some(resources.join("electron.icns")));
        }
        std::fs::write(&plist, "<key>CFBundleIconFile</key><string>../x</string>")
            .expect("写 plist");
        assert_eq!(icon_file(&app), None);
    }
}
