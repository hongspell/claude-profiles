//! Claude 自己记在数据目录里的用量：5 小时限额和每周限额各用了百分之几。只读。
//!
//! 来源是数据目录下的 `plan-usage-history.json`，Claude 隔一阵往里添一条采样：
//! `{"version":2,"samples":[{"t":<毫秒时间戳>,"org":"…","u":{"fh":39,"sd":49}}]}`。
//! `fh` 是 5 小时那项，`sd` 是每周（全部模型）那项，都是 0 到 100，都可能没有。
//! 重置时间和按模型分的每周限额不在这个文件里，这里读不到。
//! 文件很小、格式固定，所以直接在文字里找，不引 JSON 库。

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// 5 小时限额用了百分之几。
    pub five_hour: Option<u8>,
    /// 每周（全部模型）限额用了百分之几。
    pub weekly: Option<u8>,
    /// 这条采样是什么时候记的，Unix 毫秒。
    pub at_ms: u64,
}

/// 这个数据目录里最新的一条用量采样。没有这个文件（没登录过、或者 Claude 没写）就没有。
pub fn read(data_dir: &Path) -> Option<Usage> {
    let text = std::fs::read_to_string(data_dir.join("plan-usage-history.json")).ok()?;
    parse(&text)
}

/// 从文件内容里挑出时间最新的那条采样。
pub fn parse(text: &str) -> Option<Usage> {
    const TIME: &str = "\"t\":";
    let mut best: Option<Usage> = None;
    let mut rest = text;
    while let Some(at) = rest.find(TIME) {
        let after = &rest[at + TIME.len()..];
        // 这条采样到下一条的时间戳之前为止。
        let sample = &after[..after.find(TIME).unwrap_or(after.len())];
        if let Some(at_ms) = leading_number(sample)
            && best.is_none_or(|kept| at_ms >= kept.at_ms)
        {
            let percent = |key: &str| {
                let found = sample.find(key)?;
                let value = leading_number(&sample[found + key.len()..])?;
                u8::try_from(value.min(100)).ok()
            };
            best = Some(Usage {
                five_hour: percent("\"fh\":"),
                weekly: percent("\"sd\":"),
                at_ms,
            });
        }
        rest = after;
    }
    best
}

/// 开头的那个非负整数（前面可以有空白）。小数只取整数部分。
fn leading_number(text: &str) -> Option<u64> {
    let digits: String = text
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// “多久以前”：`just now`、`5 min ago`、`3 hr ago`、`16 days ago`。
pub fn ago(now_ms: u64, at_ms: u64) -> String {
    let mins = now_ms.saturating_sub(at_ms) / 60_000;
    match mins {
        0..=1 => "just now".to_owned(),
        2..=59 => format!("{mins} min ago"),
        60..=1439 => format!("{} hr ago", mins / 60),
        1440..=2879 => "1 day ago".to_owned(),
        _ => format!("{} days ago", mins / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_sample_wins() {
        let text = r#"{"version":2,"samples":[
            {"t":1000,"org":"a","u":{"fh":10,"sd":20}},
            {"t":3000,"org":"a","u":{"fh":39,"sd":49}},
            {"t":2000,"org":"a","u":{"fh":99,"sd":99}}]}"#;
        assert_eq!(
            parse(text),
            Some(Usage {
                five_hour: Some(39),
                weekly: Some(49),
                at_ms: 3000
            })
        );
    }

    #[test]
    fn missing_fields_stay_missing() {
        let only_week = parse(r#"{"samples":[{"t": 5, "u":{"sd": 100, "xu":0}}]}"#);
        assert_eq!(
            only_week,
            Some(Usage {
                five_hour: None,
                weekly: Some(100),
                at_ms: 5
            })
        );
        let empty = parse(r#"{"samples":[{"t":7,"u":{}}]}"#);
        assert_eq!(
            empty.map(|usage| (usage.five_hour, usage.weekly)),
            Some((None, None))
        );
        assert_eq!(parse(r#"{"version":2,"samples":[]}"#), None);
        assert_eq!(parse("not json at all"), None);
        // 超出范围的数压到 100。
        let over = parse(r#"{"samples":[{"t":1,"u":{"fh":250}}]}"#);
        assert_eq!(over.and_then(|usage| usage.five_hour), Some(100));
    }

    #[test]
    fn ages_are_written_roughly() {
        let min = 60_000;
        assert_eq!(ago(10 * min, 10 * min), "just now");
        assert_eq!(ago(10 * min, 5 * min), "5 min ago");
        assert_eq!(ago(200 * min, 0), "3 hr ago");
        assert_eq!(ago(1500 * min, 0), "1 day ago");
        assert_eq!(ago(16 * 1440 * min, 0), "16 days ago");
        // 时钟往回拨了也不出怪数。
        assert_eq!(ago(0, 5 * min), "just now");
    }
}
