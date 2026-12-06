//! Claude 自己记在数据目录里的用量：5 小时限额和每周限额各用了百分之几、什么时候重置。只读。
//!
//! 有两个来源：
//!
//! - 数据目录下的 `plan-usage-history.json`，Claude 隔一阵往里添一条采样：
//!   `{"version":2,"samples":[{"t":<毫秒时间戳>,"org":"…","u":{"fh":39,"sd":49}}]}`。
//!   `fh` 是 5 小时那项，`sd` 是每周（全部模型）那项，都是 0 到 100，都可能没有。里面没有重置时间。
//! - Claude 的网页缓存里存着的一份 `/usage` 接口的回答（`Cache/Cache_Data/` 下的一个文件），
//!   里面有重置时间。它多半是 zstd 压着的，所以这里用了一个只管解压的库。
//!
//! 两边谁新用谁的百分数；重置时间只有缓存里有。缓存读不到（没有、正在写、认不出）就只有百分数。
//! 这些文件都很小、格式固定，所以直接在文字里找，不引 JSON 库。

use std::io::Read;
use std::path::Path;

const HOUR_MS: u64 = 3_600_000;
const SESSION_MS: u64 = 5 * HOUR_MS;
const WEEK_MS: u64 = 7 * 24 * HOUR_MS;

/// 一项限额的这一轮什么时候到头。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Window {
    /// 不知道。
    #[default]
    Unknown,
    /// 到这个时刻（Unix 毫秒）重置。`guessed` 是说这个时刻是推出来的：
    /// 记下来的那个已经过了，照每七天一轮往后推的。
    Until { at_ms: u64, guessed: bool },
    /// 那个百分数记下来之后已经重置过了：现在用了多少，要等 Claude 再记一次才知道。
    /// `next_ms` 是照七天一轮推出来的下一次重置（只有每周那项推得出）。
    Over { next_ms: Option<u64> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// 5 小时限额用了百分之几。
    pub five_hour: Option<u8>,
    /// 每周（全部模型）限额用了百分之几。
    pub weekly: Option<u8>,
    /// 这两个数是什么时候的，Unix 毫秒。
    pub at_ms: u64,
    pub five_hour_window: Window,
    pub weekly_window: Window,
}

/// 历史文件里最新的一条采样。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sample {
    at_ms: u64,
    org: String,
    five_hour: Option<u8>,
    weekly: Option<u8>,
}

/// 缓存的那份回答里，我们用得着的两项：百分数，和重置的时刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Limits {
    session: Option<(u8, Option<u64>)>,
    weekly: Option<(u8, u64)>,
}

/// 这个数据目录里现在读得到的用量。没有历史文件（没登录过、或者 Claude 没写）就没有。
pub fn read(data_dir: &Path, now_ms: u64) -> Option<Usage> {
    let text = std::fs::read_to_string(data_dir.join("plan-usage-history.json")).ok()?;
    let sample = newest(&text)?;
    let cached = read_cached(data_dir, &sample.org);
    Some(combine(&sample, cached, now_ms))
}

/// 缓存里的那份回答，和它是什么时候存下的。
fn read_cached(data_dir: &Path, org: &str) -> Option<(Limits, u64)> {
    let key = cache_key(org);
    let path = data_dir
        .join("Cache")
        .join("Cache_Data")
        .join(cache_name(&key));
    let saved = std::fs::metadata(&path).ok()?.modified().ok()?;
    let saved_ms = saved
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_millis()).ok())?;
    let file = std::fs::read(&path).ok()?;
    let text = unpack(cached_body(&file, &key)?)?;
    Some((limits(&text)?, saved_ms))
}

/// 把两边合起来：历史文件比缓存新，百分数就用历史文件的；重置时间总是缓存的。
fn combine(sample: &Sample, cached: Option<(Limits, u64)>, now_ms: u64) -> Usage {
    let Some((limits, saved_ms)) = cached else {
        return Usage {
            five_hour: sample.five_hour,
            weekly: sample.weekly,
            at_ms: sample.at_ms,
            five_hour_window: Window::Unknown,
            weekly_window: Window::Unknown,
        };
    };
    let fresh = sample.at_ms > saved_ms;
    let pick = |ours: Option<u8>, theirs: Option<u8>| {
        if fresh {
            ours.or(theirs)
        } else {
            theirs.or(ours)
        }
    };
    let at_ms = if fresh { sample.at_ms } else { saved_ms };
    let five_hour = pick(sample.five_hour, limits.session.map(|(percent, _)| percent));
    let weekly = pick(sample.weekly, limits.weekly.map(|(percent, _)| percent));
    Usage {
        five_hour,
        weekly,
        at_ms,
        five_hour_window: match five_hour {
            Some(percent) => session_window(
                percent,
                at_ms,
                limits.session.and_then(|(_, resets)| resets),
                now_ms,
            ),
            None => Window::Unknown,
        },
        weekly_window: match (weekly, limits.weekly) {
            (Some(_), Some((_, resets))) => weekly_window(at_ms, resets, now_ms),
            _ => Window::Unknown,
        },
    }
}

/// 5 小时那项。记下的重置时刻在采样之后才作数；不然只能按“采样之后五小时一定重置过了”来猜。
fn session_window(percent: u8, at_ms: u64, resets: Option<u64>, now_ms: u64) -> Window {
    match resets {
        Some(resets) if at_ms < resets => {
            if resets > now_ms {
                Window::Until {
                    at_ms: resets,
                    guessed: false,
                }
            } else {
                Window::Over { next_ms: None }
            }
        }
        _ if percent > 0 && at_ms.saturating_add(SESSION_MS) <= now_ms => {
            Window::Over { next_ms: None }
        }
        _ => Window::Unknown,
    }
}

/// 每周那项。记下的重置时刻要是比采样还早，就照七天一轮往后推到采样之后。
fn weekly_window(at_ms: u64, reported: u64, now_ms: u64) -> Window {
    let mut end = reported;
    while end <= at_ms {
        end = end.saturating_add(WEEK_MS);
    }
    if end > now_ms {
        Window::Until {
            at_ms: end,
            guessed: end != reported,
        }
    } else {
        let mut next = end;
        while next <= now_ms {
            next = next.saturating_add(WEEK_MS);
        }
        Window::Over {
            next_ms: Some(next),
        }
    }
}

/// 从历史文件的内容里挑出时间最新的那条采样。
fn newest(text: &str) -> Option<Sample> {
    const TIME: &str = "\"t\":";
    let mut best: Option<Sample> = None;
    let mut rest = text;
    while let Some(at) = rest.find(TIME) {
        let after = &rest[at + TIME.len()..];
        // 这条采样到下一条的时间戳之前为止。
        let sample = &after[..after.find(TIME).unwrap_or(after.len())];
        if let Some(at_ms) = leading_number(sample)
            && best.as_ref().is_none_or(|kept| at_ms >= kept.at_ms)
        {
            let percent = |key: &str| {
                let found = sample.find(key)?;
                let value = leading_number(&sample[found + key.len()..])?;
                u8::try_from(value.min(100)).ok()
            };
            best = Some(Sample {
                at_ms,
                org: org_of(sample).unwrap_or_default(),
                five_hour: percent("\"fh\":"),
                weekly: percent("\"sd\":"),
            });
        }
        rest = after;
    }
    best
}

/// 采样里的组织号。只认十六进制数字和短横线：它要拼进缓存的键里。
fn org_of(sample: &str) -> Option<String> {
    const ORG: &str = "\"org\":";
    let after = sample[sample.find(ORG)? + ORG.len()..].trim_start();
    let org = after.strip_prefix('"')?.split('"').next()?;
    (org.len() == 36 && org.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
        .then(|| org.to_ascii_lowercase())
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

/// 那份回答在缓存里叫什么（缓存的键）。
fn cache_key(org: &str) -> String {
    format!("1/0/https://claude.ai/api/organizations/{org}/usage")
}

/// 缓存里存这个键的文件叫什么：键的 SHA-1 的前八个字节，当成小端的数，写成十六位十六进制。
fn cache_name(key: &str) -> String {
    let hash = sha1(key.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash[..8]);
    format!("{:016x}_0", u64::from_le_bytes(first))
}

/// SHA-1。只用来算缓存文件的名字（Chromium 就是这么起名的），不是拿来保什么密。
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in message.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6_u32),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (kept, add) in state.iter_mut().zip([a, b, c, d, e]) {
            *kept = kept.wrapping_add(add);
        }
    }
    let mut out = [0u8; 20];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    out
}

const HEADER_MAGIC: u64 = 0xfcfb_6d1b_a772_5c30;
const EOF_MAGIC: u64 = 0xf4fa_6f45_970d_41d8;
const HEADER_SIZE: usize = 24;
const EOF_SIZE: usize = 24;
/// 文件末尾那条记录的标志位：前面还跟着 32 个字节的键的 SHA-256。
const FLAG_KEY_SHA256: u32 = 2;

fn u32_at(file: &[u8], at: usize) -> Option<u32> {
    let bytes = file.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn u64_at(file: &[u8], at: usize) -> Option<u64> {
    let bytes = file.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// 从 Chromium 的一个缓存文件里切出回答的正文。文件是这么排的：
/// 头、键、正文、一条结尾记录、回答的头、（键的 SHA-256）、又一条结尾记录。
/// 键对不上、正在写（末尾不是结尾记录）、哪里量不对，都当没有。
fn cached_body<'a>(file: &'a [u8], key: &str) -> Option<&'a [u8]> {
    if u64_at(file, 0)? != HEADER_MAGIC {
        return None;
    }
    let key_len = usize::try_from(u32_at(file, 12)?).ok()?;
    let body_start = HEADER_SIZE.checked_add(key_len)?;
    if file.get(HEADER_SIZE..body_start)? != key.as_bytes() {
        return None;
    }
    let last = file.len().checked_sub(EOF_SIZE)?;
    if last < body_start || u64_at(file, last)? != EOF_MAGIC {
        return None;
    }
    let flags = u32_at(file, last + 8)?;
    let head_len = usize::try_from(u32_at(file, last + 16)?).ok()?;
    let sha = if flags & FLAG_KEY_SHA256 != 0 { 32 } else { 0 };
    let body_end = last
        .checked_sub(head_len)?
        .checked_sub(sha)?
        .checked_sub(EOF_SIZE)?;
    if body_end < body_start || u64_at(file, body_end)? != EOF_MAGIC {
        return None;
    }
    file.get(body_start..body_end)
}

/// 解压出来的东西最多这么大：那份回答只有几 KB，大得离谱的不要。
const UNPACKED_MAX: u64 = 1 << 20;

/// 正文变成文字。zstd 压着的就解开，本来就是 JSON 的直接用，别的不认。
fn unpack(body: &[u8]) -> Option<String> {
    const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
    if body.starts_with(&ZSTD) {
        let mut source = body;
        let decoder = ruzstd::decoding::StreamingDecoder::new(&mut source).ok()?;
        let mut out = Vec::new();
        decoder.take(UNPACKED_MAX).read_to_end(&mut out).ok()?;
        String::from_utf8(out).ok()
    } else if body.first() == Some(&b'{') {
        String::from_utf8(body.to_vec()).ok()
    } else {
        None
    }
}

/// 把 `{…}` 或 `[…]` 里面的东西按最外层的逗号切开。字符串里的逗号和括号不算。
fn pieces(inner: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quoted, mut escaped, mut start) = (0usize, false, false, 0);
    for (at, c) in inner.char_indices() {
        if quoted {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(inner[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    let last = inner[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// 去掉最外面那对括号。
fn inside(text: &str, open: char, close: char) -> Option<&str> {
    text.trim().strip_prefix(open)?.strip_suffix(close)
}

/// 一个对象最外层的某一项的值（原样的一段文字）。
fn member<'a>(object: &'a str, key: &str) -> Option<&'a str> {
    pieces(inside(object, '{', '}')?)
        .into_iter()
        .find_map(|piece| {
            let rest = piece
                .strip_prefix('"')?
                .strip_prefix(key)?
                .strip_prefix('"')?;
            Some(rest.trim_start().strip_prefix(':')?.trim())
        })
}

/// 那份回答里的 `limits`：5 小时（`session`）和每周全部模型（`weekly_all`）两项。别的不看。
fn limits(text: &str) -> Option<Limits> {
    let list = inside(member(text, "limits")?, '[', ']')?;
    let mut found = Limits::default();
    for limit in pieces(list) {
        let Some(percent) = member(limit, "percent")
            .and_then(leading_number)
            .and_then(|value| u8::try_from(value.min(100)).ok())
        else {
            continue;
        };
        let resets = member(limit, "resets_at")
            .and_then(|value| inside(value, '"', '"'))
            .and_then(iso_ms);
        match member(limit, "kind") {
            Some("\"session\"") => found.session = Some((percent, resets)),
            Some("\"weekly_all\"") => found.weekly = resets.map(|resets| (percent, resets)),
            _ => {}
        }
    }
    (found != Limits::default()).then_some(found)
}

/// `2026-11-19T14:00:00.181046+00:00` 这样的时刻换成 Unix 毫秒。秒以下的不要。
pub fn iso_ms(text: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    if text.as_bytes().get(10) != Some(&b'T')
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    // 结尾的时区：`Z`，或者 `+hh:mm`、`-hh:mm`。
    let offset_minutes = if text.ends_with('Z') {
        0
    } else {
        let zone = text.get(text.len().checked_sub(6)?..)?;
        let sign = match zone.as_bytes().first()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        sign * (zone.get(1..3)?.parse::<i64>().ok()? * 60 + zone.get(4..6)?.parse::<i64>().ok()?)
    };
    // 公历的日子换成从 1970-01-01 起的天数（把一年当成从三月开始，闰日就落在年尾）。
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_minutes * 60;
    u64::try_from(seconds).ok()?.checked_mul(1000)
}

/// “还有多久”：`12 min`、`4 h 12 min`、`2 d 4 h`。
pub fn left(now_ms: u64, at_ms: u64) -> String {
    let mins = at_ms.saturating_sub(now_ms) / 60_000;
    match mins {
        0 => "under a minute".to_owned(),
        1..=59 => format!("{mins} min"),
        60..=1439 => format!("{} h {} min", mins / 60, mins % 60),
        _ => format!("{} d {} h", mins / 1440, mins % 1440 / 60),
    }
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

    const ORG: &str = "01234567-89ab-cdef-0123-456789abcdef";

    fn sample(at_ms: u64, five_hour: Option<u8>, weekly: Option<u8>) -> Sample {
        Sample {
            at_ms,
            org: ORG.to_owned(),
            five_hour,
            weekly,
        }
    }

    #[test]
    fn the_newest_sample_wins() {
        let text = format!(
            r#"{{"version":2,"samples":[
            {{"t":1000,"org":"{ORG}","u":{{"fh":10,"sd":20}}}},
            {{"t":3000,"org":"{ORG}","u":{{"fh":39,"sd":49}}}},
            {{"t":2000,"org":"{ORG}","u":{{"fh":99,"sd":99}}}}]}}"#
        );
        assert_eq!(newest(&text), Some(sample(3000, Some(39), Some(49))));
    }

    #[test]
    fn missing_fields_stay_missing() {
        let only_week = newest(r#"{"samples":[{"t": 5, "u":{"sd": 100, "xu":0}}]}"#);
        assert_eq!(
            only_week.map(|s| (s.five_hour, s.weekly, s.org)),
            Some((None, Some(100), String::new()))
        );
        let empty = newest(r#"{"samples":[{"t":7,"u":{}}]}"#);
        assert_eq!(empty.map(|s| (s.five_hour, s.weekly)), Some((None, None)));
        assert_eq!(newest(r#"{"version":2,"samples":[]}"#), None);
        assert_eq!(newest("not json at all"), None);
        // 超出范围的数压到 100。
        let over = newest(r#"{"samples":[{"t":1,"u":{"fh":250}}]}"#);
        assert_eq!(over.and_then(|s| s.five_hour), Some(100));
        // 组织号里有别的字符：不要，免得拼出怪路径。
        let odd = newest(
            r#"{"samples":[{"t":1,"org":"../../../../etc/passwd-0123456789abcdef","u":{}}]}"#,
        );
        assert_eq!(odd.map(|s| s.org), Some(String::new()));
    }

    #[test]
    fn sha1_matches_the_published_examples() {
        let hex = |data: &[u8]| {
            sha1(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        assert_eq!(hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // 文件名是前八个字节倒过来念。
        assert_eq!(cache_name("abc"), "6a810647363e99a9_0");
    }

    /// 照 Chromium 的排法拼一个缓存文件。
    fn cache_file(key: &str, body: &[u8], head: &[u8], with_sha: bool) -> Vec<u8> {
        let mut file = HEADER_MAGIC.to_le_bytes().to_vec();
        file.extend_from_slice(&5u32.to_le_bytes());
        file.extend_from_slice(&(key.len() as u32).to_le_bytes());
        file.extend_from_slice(&[0; 8]);
        file.extend_from_slice(key.as_bytes());
        file.extend_from_slice(body);
        let eof = |flags: u32, size: usize| {
            let mut record = EOF_MAGIC.to_le_bytes().to_vec();
            record.extend_from_slice(&flags.to_le_bytes());
            record.extend_from_slice(&0u32.to_le_bytes());
            record.extend_from_slice(&(size as u32).to_le_bytes());
            record.extend_from_slice(&[0; 4]);
            record
        };
        file.extend_from_slice(&eof(1, body.len()));
        file.extend_from_slice(head);
        if with_sha {
            file.extend_from_slice(&[7; 32]);
        }
        file.extend_from_slice(&eof(if with_sha { 3 } else { 1 }, head.len()));
        file
    }

    #[test]
    fn the_body_is_cut_out_of_a_cache_file() {
        for with_sha in [true, false] {
            let file = cache_file("the key", b"{\"a\":1}", b"HTTP/1.1 200", with_sha);
            assert_eq!(cached_body(&file, "the key"), Some(&b"{\"a\":1}"[..]));
            // 别人的键、写了一半的、截短的：都不要。
            assert_eq!(cached_body(&file, "another"), None);
            assert_eq!(cached_body(&file[..file.len() - 1], "the key"), None);
            assert_eq!(cached_body(&file[..20], "the key"), None);
        }
        assert_eq!(cached_body(b"", "the key"), None);
    }

    #[test]
    fn a_zstd_body_is_unpacked_and_anything_else_refused() {
        // `zstd` 压出来的 `{"limits":[]}`（13 个字节放在一个不压缩的块里）。
        let mut packed = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 13, 0x69, 0x00, 0x00];
        packed.extend_from_slice(br#"{"limits":[]}"#);
        assert_eq!(unpack(&packed).as_deref(), Some(r#"{"limits":[]}"#));
        assert_eq!(
            unpack(br#"{"plain":true}"#).as_deref(),
            Some(r#"{"plain":true}"#)
        );
        assert_eq!(unpack(&[0x1f, 0x8b, 8, 0]), None);
        assert_eq!(unpack(&[0x28, 0xb5, 0x2f, 0xfd, 0xff]), None);
        assert_eq!(unpack(b""), None);
    }

    const REPLY: &str = r#"{"five_hour":null,"limits":[
        {"kind":"session","group":"session","percent":12,"severity":"normal","resets_at":null,"scope":null,"is_active":false},
        {"kind":"weekly_all","group":"weekly","percent":74.6,"severity":"normal",
         "resets_at":"2026-11-19T14:00:00.181046+00:00","scope":null,"is_active":false},
        {"kind":"weekly_scoped","group":"weekly","percent":75,"severity":"warning",
         "resets_at":"2026-11-20T14:00:00+00:00",
         "scope":{"model":{"id":null,"display_name":"A, \"B\" } ]"},"kind":"session","percent":1},"is_active":true}
      ],"extra":{"limits":[]}}"#;

    #[test]
    fn the_two_limits_are_found_in_a_reply() {
        let found = limits(REPLY).expect("有 limits");
        assert_eq!(found.session, Some((12, None)));
        assert_eq!(
            found.weekly,
            Some((74, iso_ms("2026-11-19T14:00:00Z").expect("是时刻")))
        );
        assert_eq!(limits(r#"{"limits":[]}"#), None);
        assert_eq!(limits(r#"{"other":1}"#), None);
        assert_eq!(limits("garbage"), None);
        // 每周那项没有重置时刻就不要；5 小时那项可以没有。
        let bare = limits(r#"{"limits":[{"kind":"weekly_all","percent":5,"resets_at":null}]}"#);
        assert_eq!(bare, None);
    }

    #[test]
    fn moments_are_read_with_their_time_zone() {
        assert_eq!(iso_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_ms("2000-03-01T00:00:00+00:00"), Some(951_868_800_000));
        assert_eq!(
            iso_ms("2024-02-29T12:00:00.5+00:00"),
            Some(1_709_208_000_000)
        );
        assert_eq!(
            iso_ms("2026-11-19T22:00:00+08:00"),
            iso_ms("2026-11-19T14:00:00.181046+00:00")
        );
        assert_eq!(
            iso_ms("2026-11-19T09:00:00-05:00"),
            iso_ms("2026-11-19T14:00:00Z")
        );
        for bad in [
            "",
            "2026-11-19",
            "2026-13-01T00:00:00Z",
            "2026-11-19 14:00:00Z",
            "yesterday at noon!",
        ] {
            assert_eq!(iso_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_newer_side_gives_the_percentages() {
        let reset = 10 * WEEK_MS;
        let cached = Limits {
            session: Some((80, None)),
            weekly: Some((74, reset)),
        };
        // 缓存新：用缓存的数，时刻也是缓存的。
        let usage = combine(
            &sample(1000, Some(10), Some(20)),
            Some((cached, 5000)),
            6000,
        );
        assert_eq!(
            (usage.five_hour, usage.weekly, usage.at_ms),
            (Some(80), Some(74), 5000)
        );
        assert_eq!(
            usage.weekly_window,
            Window::Until {
                at_ms: reset,
                guessed: false
            }
        );
        // 历史文件新：用它的数；重置时刻还是缓存的。
        let usage = combine(&sample(9000, Some(10), None), Some((cached, 5000)), 9500);
        assert_eq!(
            (usage.five_hour, usage.weekly, usage.at_ms),
            (Some(10), Some(74), 9000)
        );
        // 没有缓存：只有百分数。
        let usage = combine(&sample(9000, Some(10), Some(20)), None, 9500);
        assert_eq!(
            (usage.five_hour_window, usage.weekly_window),
            (Window::Unknown, Window::Unknown)
        );
    }

    #[test]
    fn a_window_ends_when_it_says_or_is_guessed() {
        let until = |at_ms, guessed| Window::Until { at_ms, guessed };
        let over = Window::Over { next_ms: None };
        // 5 小时：记下的时刻在采样之后、还没到——照它的。到了——已经重置过。
        assert_eq!(session_window(40, 100, Some(500), 200), until(500, false));
        assert_eq!(session_window(40, 100, Some(500), 500), over);
        // 没记时刻（或者记的比采样早）：过了五小时就当重置过了，没过就不知道。
        assert_eq!(session_window(40, 100, None, 100 + SESSION_MS), over);
        assert_eq!(session_window(40, 100, Some(50), 200), Window::Unknown);
        assert_eq!(
            session_window(0, 100, None, 100 + SESSION_MS),
            Window::Unknown
        );
        // 每周：记下的时刻比采样早，就往后推七天，并说明是推出来的。
        assert_eq!(weekly_window(100, 500, 200), until(500, false));
        assert_eq!(weekly_window(600, 500, 700), until(500 + WEEK_MS, true));
        assert_eq!(
            weekly_window(100, 500, 500),
            Window::Over {
                next_ms: Some(500 + WEEK_MS)
            }
        );
        assert_eq!(
            weekly_window(100, 500, 500 + 2 * WEEK_MS + 1),
            Window::Over {
                next_ms: Some(500 + 3 * WEEK_MS)
            }
        );
    }

    #[test]
    fn time_left_is_written_roughly() {
        let min = 60_000;
        assert_eq!(left(0, 30_000), "under a minute");
        assert_eq!(left(0, 12 * min), "12 min");
        assert_eq!(left(0, 252 * min), "4 h 12 min");
        assert_eq!(left(0, (2 * 1440 + 4 * 60 + 5) * min), "2 d 4 h");
        assert_eq!(left(5 * min, 0), "under a minute");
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
