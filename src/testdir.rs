//! 单元测试用的临时目录。

use std::path::{Path, PathBuf};

/// 建在系统临时目录下，离开作用域时删掉。路径是解析过符号链接的真实路径，
/// 这样可以直接和系统报上来的路径比较。
pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("claude-profiles-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("建不了测试用的临时目录");
        Self(std::fs::canonicalize(&dir).expect("临时目录的真实路径取不到"))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// 在里面造一个只有 `Info.plist` 的假应用包。
    pub fn fake_app(&self, name: &str, version: &str) -> PathBuf {
        let app = self.0.join(name);
        std::fs::create_dir_all(app.join("Contents")).expect("建不了假应用包");
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!("<key>CFBundleShortVersionString</key><string>{version}</string>"),
        )
        .expect("写不了假应用包的 Info.plist");
        app
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
