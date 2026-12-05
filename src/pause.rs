//! 什么时候不许碰窗口。纯计算。
//!
//! 定死的一条：睡眠、锁屏的时候暂停一切窗口操作，醒来只对齐一次。
//! 所以暂停不是“把边框都收起来”，而是“原地不动、什么都不做”；恢复之后照常对一次账，
//! 窗口没动过的话那次对账也是什么都不做。
//!
//! 暂停和恢复靠系统的通知（要睡了/醒了、屏幕灭了/亮了、锁了/解锁了、切到别的用户/切回来）。
//! 通知是成对的，万一漏掉“恢复”的那一个就会一直停着，所以另外定期直接问一次系统此刻的状态：
//! 连着两次都和我们以为的不一样，就信系统的。

/// 暂停的原因。可以同时有好几个，都没了才算恢复。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// 系统要睡了。
    Asleep,
    /// 屏幕灭了。
    ScreensOff,
    /// 这个登录会话不在前台（快速用户切换到了别人）。
    Away,
    /// 屏幕锁着。
    Locked,
    /// 测试用：人为暂停。不会被“问系统”自动解除。
    Test,
}

impl Reason {
    const ALL: [Reason; 5] = [
        Reason::Asleep,
        Reason::ScreensOff,
        Reason::Away,
        Reason::Locked,
        Reason::Test,
    ];

    const fn bit(self) -> u8 {
        match self {
            Reason::Asleep => 1,
            Reason::ScreensOff => 2,
            Reason::Away => 4,
            Reason::Locked => 8,
            Reason::Test => 16,
        }
    }

    pub const fn text(self) -> &'static str {
        match self {
            Reason::Asleep => "system sleep",
            Reason::ScreensOff => "screens off",
            Reason::Away => "session not in front",
            Reason::Locked => "screen locked",
            Reason::Test => "test pause",
        }
    }
}

/// 直接问系统得到的此刻的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    /// 这个登录会话是不是在前台。
    pub on_console: bool,
    pub locked: bool,
    pub display_asleep: bool,
}

/// 系统说“要睡了”之后，我们自己还醒着这么久，就认定它没睡或者已经醒了。
/// 这里的时间是进程自己走过的时间，系统睡着的那段不算在内。
pub const ASLEEP_DOUBT_MS: u64 = 60_000;
/// 连着这么多次问到的状态都和我们以为的不一样，才改。
const DOUBTS_NEEDED: u8 = 2;

#[derive(Debug, Default)]
pub struct Pause {
    reasons: u8,
    asleep_since: Option<u64>,
    /// 每个原因连着被“问系统”否定了几次。下标和 `Reason::ALL` 对应。
    doubts: [u8; 5],
}

impl Pause {
    pub fn active(&self) -> bool {
        self.reasons != 0
    }

    pub fn has(&self, reason: Reason) -> bool {
        self.reasons & reason.bit() != 0
    }

    /// 现在有哪些原因。
    #[cfg(test)]
    pub fn reasons(&self) -> Vec<Reason> {
        Reason::ALL
            .into_iter()
            .filter(|reason| self.has(*reason))
            .collect()
    }

    /// 来了一个“暂停”的通知。返回是不是因此从“没停”变成“停了”。
    pub fn set(&mut self, reason: Reason, now: u64) -> bool {
        let was = self.active();
        self.reasons |= reason.bit();
        self.forget_doubt(reason);
        if reason == Reason::Asleep {
            self.asleep_since = Some(now);
        }
        !was
    }

    /// 来了一个“恢复”的通知。返回是不是因此从“停了”变成“没停”。
    pub fn clear(&mut self, reason: Reason) -> bool {
        let was = self.active();
        self.reasons &= !reason.bit();
        self.forget_doubt(reason);
        if reason == Reason::Asleep {
            self.asleep_since = None;
        }
        was && !self.active()
    }

    fn forget_doubt(&mut self, reason: Reason) {
        if let Some(index) = Reason::ALL.iter().position(|each| *each == reason) {
            self.doubts[index] = 0;
        }
    }

    /// 拿直接问到的状态核对一次。返回这一次被解除的原因（通知漏了的那些）。
    /// 只解除、不新增：新增暂停只认通知，免得问到的状态有一项不可靠就把界面一直停着。
    pub fn review(&mut self, now: u64, seen: Session) -> Vec<Reason> {
        let mut lifted = Vec::new();
        for (index, reason) in Reason::ALL.into_iter().enumerate() {
            if !self.has(reason) {
                self.doubts[index] = 0;
                continue;
            }
            let contradicted = match reason {
                // 屏幕还灭着就不算醒了：合着盖子时系统会自己醒一阵干后台的活，进程照样在走。
                Reason::Asleep => {
                    !seen.display_asleep
                        && self
                            .asleep_since
                            .is_some_and(|since| now.saturating_sub(since) >= ASLEEP_DOUBT_MS)
                }
                Reason::ScreensOff => !seen.display_asleep,
                Reason::Away => seen.on_console,
                Reason::Locked => !seen.locked,
                Reason::Test => false,
            };
            if !contradicted {
                self.doubts[index] = 0;
                continue;
            }
            self.doubts[index] += 1;
            if self.doubts[index] >= DOUBTS_NEEDED {
                self.clear(reason);
                lifted.push(reason);
            }
        }
        lifted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: Session = Session {
        on_console: true,
        locked: false,
        display_asleep: false,
    };

    #[test]
    fn it_is_paused_until_every_reason_is_gone() {
        let mut pause = Pause::default();
        assert!(!pause.active());
        // 合上盖子：屏幕灭、锁屏、睡眠，一个接一个来。只有第一个算“开始暂停”。
        assert!(pause.set(Reason::ScreensOff, 0));
        assert!(!pause.set(Reason::Locked, 10));
        assert!(!pause.set(Reason::Asleep, 20));
        assert_eq!(
            pause.reasons(),
            [Reason::Asleep, Reason::ScreensOff, Reason::Locked]
        );
        // 打开盖子：醒了、屏幕亮了，但还锁着。
        assert!(!pause.clear(Reason::Asleep));
        assert!(!pause.clear(Reason::ScreensOff));
        assert!(pause.active());
        // 解锁：只有最后一个算“恢复”，上层只在这时对齐一次。
        assert!(pause.clear(Reason::Locked));
        assert!(!pause.active());
        // 重复的“恢复”通知不算数。
        assert!(!pause.clear(Reason::Locked));
    }

    #[test]
    fn a_missed_unlock_is_noticed_by_asking_twice() {
        let mut pause = Pause::default();
        pause.set(Reason::Locked, 0);
        // 还锁着的时候去问：不动。
        let locked = Session {
            locked: true,
            ..NORMAL
        };
        assert_eq!(pause.review(2000, locked), []);
        // 解锁通知漏了。问一次不够，连着两次才信。
        assert_eq!(pause.review(4000, NORMAL), []);
        assert!(pause.active());
        assert_eq!(pause.review(6000, NORMAL), [Reason::Locked]);
        assert!(!pause.active());
    }

    #[test]
    fn one_odd_answer_in_between_does_not_count() {
        let mut pause = Pause::default();
        pause.set(Reason::ScreensOff, 0);
        let off = Session {
            display_asleep: true,
            ..NORMAL
        };
        assert_eq!(pause.review(2000, NORMAL), []);
        assert_eq!(pause.review(4000, off), []);
        assert_eq!(pause.review(6000, NORMAL), []);
        assert!(pause.active());
        assert_eq!(pause.review(8000, NORMAL), [Reason::ScreensOff]);
    }

    #[test]
    fn sleep_that_never_ends_is_given_up_on() {
        let mut pause = Pause::default();
        // 屏幕还灭着（合着盖子、系统自己醒来干活）：走了多久都不算醒。
        let dark = Session {
            display_asleep: true,
            ..NORMAL
        };
        pause.set(Reason::Asleep, 0);
        for round in 0..10 {
            assert_eq!(pause.review(ASLEEP_DOUBT_MS * (2 + round), dark), []);
        }
        assert!(pause.has(Reason::Asleep));
        pause.set(Reason::Asleep, 1000);
        // 系统真睡着的时候我们不在跑，时间也不走；一直在跑、过了很久，说明它没睡或者早醒了。
        assert_eq!(pause.review(1000 + ASLEEP_DOUBT_MS - 1, NORMAL), []);
        assert_eq!(pause.review(1000 + ASLEEP_DOUBT_MS, NORMAL), []);
        assert_eq!(
            pause.review(1000 + ASLEEP_DOUBT_MS + 2000, NORMAL),
            [Reason::Asleep]
        );
        assert!(!pause.active());
    }

    #[test]
    fn asking_never_pauses_and_never_lifts_a_test_pause() {
        let mut pause = Pause::default();
        let everything_wrong = Session {
            on_console: false,
            locked: true,
            display_asleep: true,
        };
        for tick in 0..10 {
            assert_eq!(pause.review(tick * 2000, everything_wrong), []);
        }
        assert!(!pause.active());
        pause.set(Reason::Test, 0);
        for tick in 0..10 {
            assert_eq!(pause.review(tick * 2000, NORMAL), []);
        }
        assert!(pause.has(Reason::Test));
    }

    #[test]
    fn a_fresh_notification_resets_the_doubt() {
        let mut pause = Pause::default();
        pause.set(Reason::Locked, 0);
        assert_eq!(pause.review(2000, NORMAL), []);
        // 又来了一次“锁了”：之前那次怀疑不算了。
        pause.set(Reason::Locked, 3000);
        assert_eq!(pause.review(4000, NORMAL), []);
        assert!(pause.active());
        assert_eq!(pause.review(6000, NORMAL), [Reason::Locked]);
    }
}
