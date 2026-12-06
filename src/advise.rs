//! 跨账号的比较和预测：哪个账号此刻余量最多，照现在的速度一个额度撑不撑得到重置。
//!
//! 纯计算。进来的是 `usage` 读出来的数（Claude 自己记在本地的，不联网），所以结论只和那份数一样新：
//! 有的账号只在启动时刷新，那就是启动那一刻的结论。

use crate::usage::{Usage, Window};

/// 两个额度各自的周期。
pub const FIVE_HOURS_MS: u64 = 5 * 60 * 60 * 1000;
pub const WEEK_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// 周期过了这么一小段（二十分之一）才预测：刚开始的时候一两条消息就能把速度算得很离谱。
const PACE_AFTER: u64 = 20;
/// 用了不到这么多也不预测，同样的道理。
const PACE_FROM: u8 = 3;

/// 一个额度此刻实际算用了多少。记下的数比它的重置时间还旧，说明之后已经清零过。
pub fn effective(percent: Option<u8>, window: Window) -> Option<u8> {
    match window {
        Window::Over { .. } => percent.map(|_| 0),
        Window::Unknown | Window::Until { .. } => percent,
    }
}

/// 一个账号有多“紧”：两个额度里用得多的那个。一个数都没有就不知道。
pub fn pressure(usage: &Usage) -> Option<u8> {
    let five = effective(usage.five_hour, usage.five_hour_window);
    let week = effective(usage.weekly, usage.weekly_window);
    match (five, week) {
        (Some(five), Some(week)) => Some(five.max(week)),
        (one, other) => one.or(other),
    }
}

/// 余量最多的是第几个。至少要有两个账号有数才谈得上比较，并且最松的那个也得还没用完；
/// 一样松的时候取排在前面的。
pub fn roomiest(pressures: &[Option<u8>]) -> Option<usize> {
    let known = pressures.iter().flatten().count();
    let (index, best) = pressures
        .iter()
        .enumerate()
        .filter_map(|(index, pressure)| pressure.map(|pressure| (index, pressure)))
        .min_by_key(|(index, pressure)| (*pressure, *index))?;
    (known >= 2 && best < 100).then_some(index)
}

/// 照现在的速度，一个额度到重置的时候会怎样。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// 撑得到重置，到时候大约用到百分之几。
    Ends(u8),
    /// 撑不到：大约在 `at_ms` 用完，比重置早 `early_ms`。
    Full { at_ms: u64, early_ms: u64 },
}

/// 按“这个周期开始到记下这个数为止”的平均速度往后推。`span_ms` 是周期多长，`as_of_ms` 是这个数是什么时候的。
/// 不知道什么时候重置、周期才刚开始、用得太少、或者已经用完了，都不预测。
pub fn pace(percent: u8, window: Window, span_ms: u64, as_of_ms: u64) -> Option<Pace> {
    let Window::Until { at_ms: reset, .. } = window else {
        return None;
    };
    let start = reset.checked_sub(span_ms)?;
    let elapsed = as_of_ms.checked_sub(start)?;
    if as_of_ms >= reset || elapsed < span_ms / PACE_AFTER || !(PACE_FROM..100).contains(&percent) {
        return None;
    }
    let percent = u64::from(percent);
    let ends = percent * span_ms / elapsed;
    if ends < 100 {
        return Some(Pace::Ends(ends as u8));
    }
    let at_ms = start + elapsed * 100 / percent;
    Some(Pace::Full {
        at_ms,
        early_ms: reset.saturating_sub(at_ms),
    })
}

/// 一个账号的用量，写成菜单里的两小段。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Brief {
    /// 两个额度各用了多少：`5h 39% · 7d 92%`。只有一个数就只写一个。
    pub used: String,
    /// 更紧的那个额度的下文：撑不到重置就写早多久用完，否则写多久后重置；后面是这份数多旧。
    pub detail: String,
    /// 更紧的那个额度照现在的速度撑不到重置。
    pub early: bool,
}

/// 把一个账号的用量写成 [`Brief`]。一个数都没有就是空的。
pub fn brief(usage: &Usage, now_ms: u64) -> Brief {
    let limits = [
        ("5h", usage.five_hour, usage.five_hour_window, FIVE_HOURS_MS),
        ("7d", usage.weekly, usage.weekly_window, WEEK_MS),
    ];
    let known: Vec<_> = limits
        .into_iter()
        .filter_map(|(label, percent, window, span)| {
            let shown = effective(percent, window)?;
            Some((label, shown, percent?, window, span))
        })
        .collect();
    // 更紧的那个；一样紧取五小时的（它先到）。
    let Some(tight) = known
        .iter()
        .enumerate()
        .max_by_key(|(index, limit)| (limit.1, std::cmp::Reverse(*index)))
        .map(|(_, limit)| *limit)
    else {
        return Brief::default();
    };
    let used = known
        .iter()
        .map(|(label, shown, ..)| format!("{label} {shown}%"))
        .collect::<Vec<_>>()
        .join(" · ");
    let (_, _, percent, window, span) = tight;
    let ahead = pace(percent, window, span, usage.at_ms);
    let next = match (ahead, window) {
        (Some(Pace::Full { early_ms, .. }), _) => {
            format!("full ~{} early", crate::usage::left(0, early_ms))
        }
        (_, Window::Until { at_ms, guessed }) => format!(
            "resets in {}{}",
            if guessed { "~" } else { "" },
            crate::usage::left(now_ms, at_ms)
        ),
        (_, Window::Over { .. }) => "reset since".to_owned(),
        (_, Window::Unknown) => String::new(),
    };
    let age = crate::usage::ago(now_ms, usage.at_ms);
    Brief {
        used,
        detail: if next.is_empty() {
            age
        } else {
            format!("{next} · {age}")
        },
        early: matches!(ahead, Some(Pace::Full { .. })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60 * 1000;
    const DAY: u64 = 24 * HOUR;
    /// 一个周期的开头，随便取的一个时刻。
    const START: u64 = 1_800_000_000_000;

    fn until(at_ms: u64) -> Window {
        Window::Until {
            at_ms,
            guessed: false,
        }
    }

    fn usage(five: Option<u8>, week: Option<u8>, week_window: Window) -> Usage {
        Usage {
            five_hour: five,
            weekly: week,
            at_ms: START,
            five_hour_window: Window::Unknown,
            weekly_window: week_window,
        }
    }

    #[test]
    fn a_number_older_than_its_reset_counts_as_zero() {
        let over = Window::Over { next_ms: None };
        assert_eq!(effective(Some(74), over), Some(0));
        assert_eq!(effective(None, over), None);
        assert_eq!(effective(Some(74), until(START)), Some(74));
        assert_eq!(effective(Some(74), Window::Unknown), Some(74));
    }

    #[test]
    fn the_tighter_limit_decides() {
        let later = until(START + DAY);
        assert_eq!(pressure(&usage(Some(90), Some(10), later)), Some(90));
        assert_eq!(pressure(&usage(Some(5), Some(60), later)), Some(60));
        assert_eq!(pressure(&usage(None, Some(19), later)), Some(19));
        assert_eq!(pressure(&usage(None, None, later)), None);
        // 每周的数是重置之前的：只剩 5 小时那个算数。
        let over = Window::Over { next_ms: None };
        assert_eq!(pressure(&usage(Some(30), Some(96), over)), Some(30));
    }

    #[test]
    fn the_roomiest_needs_something_to_compare_with() {
        assert_eq!(roomiest(&[Some(80), Some(19), None]), Some(1));
        assert_eq!(roomiest(&[Some(19), Some(19)]), Some(0));
        // 只有一个账号有数：没的比。
        assert_eq!(roomiest(&[Some(19), None]), None);
        assert_eq!(roomiest(&[]), None);
        // 都用完了：没有哪个值得推荐。
        assert_eq!(roomiest(&[Some(100), Some(100)]), None);
    }

    #[test]
    fn a_steady_pace_either_lasts_or_runs_out_early() {
        let reset = until(START + WEEK_MS);
        // 过了一半，用了三成：到重置大约六成。
        assert_eq!(
            pace(30, reset, WEEK_MS, START + WEEK_MS / 2),
            Some(Pace::Ends(60))
        );
        // 过了两天用了一半：第四天用完，比重置早三天。
        assert_eq!(
            pace(50, reset, WEEK_MS, START + 2 * DAY),
            Some(Pace::Full {
                at_ms: START + 4 * DAY,
                early_ms: 3 * DAY
            })
        );
        // 五小时的额度是同一个算法。
        assert_eq!(
            pace(
                80,
                until(START + FIVE_HOURS_MS),
                FIVE_HOURS_MS,
                START + 2 * HOUR
            ),
            Some(Pace::Full {
                at_ms: START + 2 * HOUR + HOUR / 2,
                early_ms: 2 * HOUR + HOUR / 2
            })
        );
    }

    #[test]
    fn an_account_is_summed_up_in_two_short_pieces() {
        let now = START + 2 * DAY;
        let mut one = usage(Some(39), Some(50), until(START + WEEK_MS));
        one.at_ms = now;
        let said = brief(&one, now);
        assert_eq!(said.used, "5h 39% · 7d 50%");
        // 每周的更紧，照这个速度第四天就用完。
        assert!(said.early);
        assert!(said.detail.starts_with("full ~3 d"), "{}", said.detail);

        // 只有每周的数，撑得到重置：写多久后重置。
        let mut calm = usage(None, Some(19), until(START + WEEK_MS));
        calm.at_ms = now;
        let said = brief(&calm, now);
        assert_eq!(said.used, "7d 19%");
        assert!(!said.early);
        assert!(said.detail.starts_with("resets in 5 d"), "{}", said.detail);

        // 每周的数比重置还旧：按零算，不再是更紧的那个。
        let stale = usage(Some(30), Some(96), Window::Over { next_ms: None });
        assert_eq!(brief(&stale, now).used, "5h 30% · 7d 0%");
        assert_eq!(
            brief(&usage(None, None, Window::Unknown), now),
            Brief::default()
        );
    }

    #[test]
    fn no_forecast_without_enough_to_go_on() {
        let reset = until(START + WEEK_MS);
        // 周期才刚开始。
        assert_eq!(pace(10, reset, WEEK_MS, START + HOUR), None);
        // 用得太少，或者已经用完。
        assert_eq!(pace(2, reset, WEEK_MS, START + 3 * DAY), None);
        assert_eq!(pace(100, reset, WEEK_MS, START + 3 * DAY), None);
        // 不知道什么时候重置，或者这个数比重置还旧。
        assert_eq!(pace(40, Window::Unknown, WEEK_MS, START + 3 * DAY), None);
        let over = Window::Over { next_ms: None };
        assert_eq!(pace(40, over, WEEK_MS, START + 3 * DAY), None);
        assert_eq!(pace(40, reset, WEEK_MS, START + WEEK_MS + HOUR), None);
        // 记下的时刻比周期的开头还早（重置时间是推算的、不准）。
        assert_eq!(pace(40, reset, WEEK_MS, START - HOUR), None);
    }
}
