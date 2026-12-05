//! 一个数据目录占了多少地方、是什么时候建的。只读，不改任何东西。

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// 这个目录连同里面所有东西实际占了多少字节（按占用的磁盘块算，和访达里“磁盘上的大小”是一个意思）。
/// 不跟着符号链接走；读不了的就跳过。目录大的话要数一阵，别在主线程上调。
pub fn folder_bytes(root: &Path) -> u64 {
    let mut total = 0u64;
    let mut todo: Vec<PathBuf> = vec![root.to_owned()];
    while let Some(path) = todo.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        total = total.saturating_add(meta.blocks().saturating_mul(512));
        if !meta.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        todo.extend(entries.flatten().map(|entry| entry.path()));
    }
    total
}

/// 字节数写成给人看的样子，和访达一样按 1000 进位：`820 KB`、`64 MB`、`13.5 GB`。
pub fn human(bytes: u64) -> String {
    const KB: f64 = 1000.0;
    let value = bytes as f64;
    if value < KB * KB {
        format!("{:.0} KB", (value / KB).ceil())
    } else if value < KB * KB * KB {
        format!("{:.0} MB", value / (KB * KB))
    } else {
        format!("{:.1} GB", value / (KB * KB * KB))
    }
}

/// `2026-06-30 12:00:00` 这样的时间写成 `Jun 30`；年份和 `this_year` 不一样的话带上年份。
pub fn month_day(stamp: &str, this_year: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let date = stamp.split(' ').next()?;
    let mut parts = date.split('-');
    let year = parts.next()?;
    let month: usize = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let name = MONTHS.get(month.checked_sub(1)?)?;
    Some(if year == this_year {
        format!("{name} {day}")
    } else {
        format!("{name} {day}, {year}")
    })
}

/// 这个目录是哪天建的（本地时间），写成 `Jun 30`。问不到就没有。
pub fn created(path: &Path) -> Option<String> {
    let made = std::fs::metadata(path).ok()?.created().ok()?;
    let secs = made.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let stamp = crate::ffi::local_time_at(i64::try_from(secs).ok()?);
    let now = crate::ffi::local_time();
    month_day(&stamp, now.split('-').next()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_like_the_finder() {
        assert_eq!(human(0), "0 KB");
        assert_eq!(human(1), "1 KB");
        assert_eq!(human(820_000), "820 KB");
        assert_eq!(human(64_400_000), "64 MB");
        assert_eq!(human(13_540_000_000), "13.5 GB");
    }

    #[test]
    fn dates_drop_the_year_when_it_is_this_year() {
        assert_eq!(
            month_day("2026-06-30 12:00:00", "2026").as_deref(),
            Some("Jun 30")
        );
        assert_eq!(
            month_day("2025-12-01 00:00:00", "2026").as_deref(),
            Some("Dec 1, 2025")
        );
        assert_eq!(month_day("2026-13-01 00:00:00", "2026"), None);
        assert_eq!(month_day("nonsense", "2026"), None);
    }

    #[test]
    fn a_folder_is_counted_with_what_is_inside() {
        let dir = crate::testdir::TestDir::new("disk");
        let inner = dir.path().join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("file"), vec![7u8; 100_000]).unwrap();
        assert!(folder_bytes(dir.path()) >= 100_000);
        assert_eq!(folder_bytes(&dir.path().join("missing")), 0);
    }
}
