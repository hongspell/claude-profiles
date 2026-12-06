//! 边框跟着窗口走的规则。纯计算：进来的是窗口服务器的一次次观察，出去的是“对哪个边框窗口做什么”。
//!
//! 定死的几条（起因是见过同类工具把边框拆了建、建了拆，一路泄漏出上万个窗口）：
//!
//! - 边框窗口放在一个池子里，池子只增不减，最多 `cap` 个。目标窗口没了，边框只是收起来，留着给下一个目标用。
//!   所以无论目标怎么开、关、移动，建出来的边框窗口总数不会超过 `cap`，任何路径都没有“拆掉重建”。
//! - 位置对不上、叠放次序不对，只是重新摆、重新排，并且限速：同一个边框两次纠正之间至少隔一段时间。
//! - 纠正了几次还是不对就不再纠正：记一笔，位置不对的收起来，次序不对的随它去，等目标自己有了变化再试。
//!   实测过一种一定对不上的情况：锁屏期间窗口服务器报给别的进程的窗口位置是缩小到 0.9 倍之后的，
//!   照它摆的边框自己也被缩一次，永远对不上。碰到这种事不能没完没了地折腾。
//! - 目标在动的时候边框先收起来，停稳了再摆上去。不追着窗口跑。

use crate::geom::Rect;
use crate::ui::windows::WindowInfo;

/// 池子的上限：同时最多给这么多个窗口画边框。
pub const MAX_BORDERS: usize = 8;
/// 目标停在同一个位置这么久，才把边框摆上去。
pub const SETTLE_MS: u64 = 150;
/// 同一个边框两次纠正（重新摆、重新排）之间至少隔这么久。纠正不起作用时不至于每一拍都去折腾窗口服务器。
pub const CORRECT_EVERY_MS: u64 = 400;
/// 同一个位置上，边框纠正了这么多次还是不对，就不再纠正。
pub const MAX_CORRECTIONS: u8 = 3;
/// 次序排不上去、等目标前面的窗口换了再试，这样最多来几轮。目标自己动过、或者排上去了，重新计。
pub const MAX_REORDER_ROUNDS: u8 = 5;
/// 比这小的窗口不画边框：提示条、下拉菜单、全屏时那条看不见的工具栏之类。
const MIN_W: f64 = 200.0;
const MIN_H: f64 = 120.0;
/// 已经画着边框的窗口，缩到比这还小才不画。调度中心打开的时候，窗口服务器报的是缩略图的位置和大小
/// （实测），窗口一多，缩略图就比上面那个下限小了；它还是同一个窗口，边框该跟过去。
const KEPT_W: f64 = 48.0;
const KEPT_H: f64 = 32.0;

/// 一次观察里的一个目标窗口。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target {
    pub id: u32,
    /// 窗口服务器的坐标。
    pub bounds: Rect,
    /// 屏幕上紧挨在它前面的那个窗口。它自己就在最前面时没有。
    pub in_front: Option<u32>,
}

/// 从“屏幕上的窗口，从前到后”里挑出某个进程的、该画边框的窗口。
/// `kept` 是已经画着边框的那些窗口（见 [`Tracker::bound`]）：它们缩小了也还算。
pub fn targets(on_screen: &[WindowInfo], pid: i32, kept: &[u32]) -> Vec<Target> {
    on_screen
        .iter()
        .enumerate()
        .filter(|(_, window)| {
            window.pid == pid
                && window.layer == 0
                && window.on_screen
                && window.alpha > 0.0
                && ((window.bounds.w >= MIN_W && window.bounds.h >= MIN_H)
                    || (kept.contains(&window.id)
                        && window.bounds.w >= KEPT_W
                        && window.bounds.h >= KEPT_H))
        })
        .map(|(index, window)| Target {
            id: window.id,
            bounds: window.bounds,
            in_front: index.checked_sub(1).map(|front| on_screen[front].id),
        })
        .collect()
}

/// 全屏的窗口上方留给刘海和菜单栏的那一条，最多这么高。
const TOP_STRIP_MAX: f64 = 44.0;

/// 这个窗口是不是占满了一块屏幕（全屏）。全屏的窗口四个角是直的，边框也要画成直角。
/// `displays` 是每块屏幕的范围，和 `bounds` 同一套坐标（窗口服务器的）。
pub fn fills_a_display(bounds: Rect, displays: &[Rect]) -> bool {
    displays.iter().any(|display| {
        let top_gap = bounds.y - display.y;
        (bounds.x - display.x).abs() < 1.0
            && (bounds.w - display.w).abs() < 1.0
            && ((bounds.y + bounds.h) - (display.y + display.h)).abs() < 1.0
            && (-1.0..TOP_STRIP_MAX).contains(&top_gap)
    })
}

/// 要对边框窗口做的一件事。`slot` 是池子里的第几个。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    /// 池子里添一个边框窗口，它就是第 `slot` 个。建好之后用 [`Tracker::created`] 报上它的窗口编号。
    Create { slot: usize },
    /// 收起来（不销毁）。
    Hide { slot: usize },
    /// 摆到这个位置、排到这个目标的正上方、显示出来。
    Place {
        slot: usize,
        target: u32,
        bounds: Rect,
    },
    /// 位置是对的，只是叠放次序不对了：重新排到目标的正上方。
    Raise { slot: usize, target: u32 },
}

/// 要记进日志的事。它们不是对窗口的操作。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Note {
    /// 边框摆了几次都不在要它在的位置上：已经收起来了，等目标动了再试。
    Misplaced {
        target: u32,
        wanted: Rect,
        actual: Rect,
    },
    /// 边框排不到目标的正上方：随它去，等目标前面的窗口换了再试。
    Misordered { target: u32, front: Option<u32> },
    /// 目标比池子多，多出来的这几个没有边框。
    Overflow { targets: usize, cap: usize },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// 等目标停稳。边框收着。
    Settling,
    /// 边框摆上去了。`corrected_at` 是上一次摆或者纠正的时刻，`tries` 是连着纠正了几次还没对。
    Shown { corrected_at: u64, tries: u8 },
    /// 位置纠正不过来，放弃了，边框已经收起。目标再动才重新来。
    Misplaced,
    /// 次序纠正不过来，放弃了，边框留在原处。目标前面的窗口换了才重新来。
    Misordered { front: Option<u32> },
}

impl Phase {
    /// 这个阶段里边框是不是显示着。
    fn on_screen(self) -> bool {
        matches!(self, Phase::Shown { .. } | Phase::Misordered { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Bound {
    target: u32,
    /// 上一次观察到的目标位置。
    seen: Rect,
    /// 目标从什么时候起一直在这个位置。
    steady_since: u64,
    phase: Phase,
    /// 次序排不上去已经放弃过几轮。
    reorder_rounds: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Slot {
    /// 这个槽的边框窗口的编号。建好之后才有。
    window: Option<u32>,
    bound: Option<Bound>,
}

/// 做过的事的计数，写日志用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub created: u32,
    pub placed: u32,
    pub hidden: u32,
    pub raised: u32,
    /// 边框的实际位置和目标对不上、因而重新摆的次数。
    pub realigned: u32,
    /// 纠正不过来、放弃的次数。
    pub given_up: u32,
}

#[derive(Debug)]
pub struct Tracker {
    slots: Vec<Slot>,
    cap: usize,
    tally: Tally,
    notes: Vec<Note>,
    overflowing: bool,
}

impl Tracker {
    pub fn new(cap: usize) -> Self {
        Self {
            slots: Vec::new(),
            cap,
            tally: Tally::default(),
            notes: Vec::new(),
            overflowing: false,
        }
    }

    pub fn tally(&self) -> Tally {
        self.tally
    }

    /// 上次取过之后新记下的事。取走就清空。
    pub fn take_notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
    }

    /// 池子里现在有几个边框窗口（包括收起来的）。
    #[cfg(test)]
    pub fn pool_size(&self) -> usize {
        self.slots.len()
    }

    /// 现在有边框跟着的那些目标窗口。
    pub fn bound(&self) -> Vec<u32> {
        self.slots
            .iter()
            .filter_map(|slot| slot.bound.map(|bound| bound.target))
            .collect()
    }

    /// 还有没有边框在等目标停稳。有的话下一次观察要来得快一些。
    pub fn unsettled(&self) -> bool {
        self.slots.iter().any(|slot| {
            slot.bound
                .is_some_and(|bound| bound.phase == Phase::Settling)
        })
    }

    /// 现在显示着的边框有几个。
    #[cfg(test)]
    pub fn shown(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.bound.is_some_and(|bound| bound.phase.on_screen()))
            .count()
    }

    /// 第 `slot` 个边框窗口建好了，这是它的窗口编号。
    pub fn created(&mut self, slot: usize, window: u32) {
        if let Some(slot) = self.slots.get_mut(slot) {
            slot.window = Some(window);
        }
    }

    /// 全部收起来，绑定也解开：没有东西要画、调度中心打开的时候用。池子不动。
    pub fn stand_down(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot
                .bound
                .take()
                .is_some_and(|bound| bound.phase.on_screen())
            {
                actions.push(Action::Hide { slot: index });
            }
        }
        self.tally.hidden += actions.len() as u32;
        self.overflowing = false;
        actions
    }

    /// 一次观察。`now` 是单调递增的毫秒数；`targets` 是这一刻的目标窗口；
    /// `borders` 是这一刻屏幕上我们自己那些边框窗口的编号和实际位置。
    pub fn observe(
        &mut self,
        now: u64,
        targets: &[Target],
        borders: &[(u32, Rect)],
    ) -> Vec<Action> {
        let mut actions = Vec::new();

        // 目标没了的，收起来、解开。
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let gone = slot
                .bound
                .is_some_and(|bound| !targets.iter().any(|target| target.id == bound.target));
            if gone
                && slot
                    .bound
                    .take()
                    .is_some_and(|bound| bound.phase.on_screen())
            {
                actions.push(Action::Hide { slot: index });
                self.tally.hidden += 1;
            }
        }

        // 新出现的目标，找一个空着的；没有空的、池子又没满，就添一个。
        let mut left_out = 0;
        for target in targets {
            let bound_already = self
                .slots
                .iter()
                .any(|slot| slot.bound.is_some_and(|bound| bound.target == target.id));
            if bound_already {
                continue;
            }
            let free = self.slots.iter().position(|slot| slot.bound.is_none());
            let index = match free {
                Some(index) => index,
                None if self.slots.len() < self.cap => {
                    self.slots.push(Slot::default());
                    let index = self.slots.len() - 1;
                    actions.push(Action::Create { slot: index });
                    self.tally.created += 1;
                    index
                }
                None => {
                    left_out += 1;
                    continue;
                }
            };
            self.slots[index].bound = Some(Bound {
                target: target.id,
                seen: target.bounds,
                steady_since: now,
                phase: Phase::Settling,
                reorder_rounds: 0,
            });
        }
        // 只在“开始不够用”的那一刻记一笔，不是每次观察都记。
        if left_out > 0 && !self.overflowing {
            self.notes.push(Note::Overflow {
                targets: targets.len(),
                cap: self.cap,
            });
        }
        self.overflowing = left_out > 0;

        for (index, slot) in self.slots.iter_mut().enumerate() {
            let Some(bound) = slot.bound.as_mut() else {
                continue;
            };
            let Some(target) = targets.iter().find(|target| target.id == bound.target) else {
                continue;
            };
            if !target.bounds.same_as(bound.seen) {
                // 它在动：记下新位置，边框先收起来。之前放弃过的也从头再来。
                bound.seen = target.bounds;
                bound.steady_since = now;
                if bound.phase.on_screen() {
                    actions.push(Action::Hide { slot: index });
                    self.tally.hidden += 1;
                }
                bound.phase = Phase::Settling;
                bound.reorder_rounds = 0;
                continue;
            }
            let (corrected_at, tries) = match bound.phase {
                Phase::Settling => {
                    if now.saturating_sub(bound.steady_since) >= SETTLE_MS {
                        bound.phase = Phase::Shown {
                            corrected_at: now,
                            tries: 0,
                        };
                        actions.push(Action::Place {
                            slot: index,
                            target: target.id,
                            bounds: target.bounds,
                        });
                        self.tally.placed += 1;
                    }
                    continue;
                }
                Phase::Misplaced => continue,
                Phase::Misordered { front } if front == target.in_front => continue,
                // 试过好几轮都排不上去：不再跟着别人的窗口一轮轮折腾，等目标自己动了再说。
                Phase::Misordered { .. } if bound.reorder_rounds >= MAX_REORDER_ROUNDS => continue,
                // 目标前面的窗口换了：之前排不上去的，现在可以再试。
                Phase::Misordered { .. } => (None, 0),
                Phase::Shown {
                    corrected_at,
                    tries,
                } => (Some(corrected_at), tries),
            };
            // 显示着、目标也没动：看边框是不是还在该在的地方。
            let actual = slot
                .window
                .and_then(|window| borders.iter().find(|(id, _)| *id == window))
                .map(|(_, rect)| *rect);
            let misplaced = actual.filter(|rect| !rect.same_as(target.bounds));
            let adjacent = slot.window.is_some() && target.in_front == slot.window;
            if actual.is_some() && misplaced.is_none() && adjacent {
                // 一切都对。之前纠正过的次数不算了。
                bound.reorder_rounds = 0;
                bound.phase = Phase::Shown {
                    corrected_at: corrected_at.unwrap_or(now),
                    tries: 0,
                };
                continue;
            }
            // 纠正要限速：不起作用时不至于每一拍都去折腾窗口服务器。
            if corrected_at.is_some_and(|at| now.saturating_sub(at) < CORRECT_EVERY_MS) {
                continue;
            }
            if tries >= MAX_CORRECTIONS {
                self.tally.given_up += 1;
                match misplaced {
                    // 摆不到位的边框比没有边框更糟：收起来。
                    Some(rect) => {
                        bound.phase = Phase::Misplaced;
                        actions.push(Action::Hide { slot: index });
                        self.tally.hidden += 1;
                        self.notes.push(Note::Misplaced {
                            target: target.id,
                            wanted: target.bounds,
                            actual: rect,
                        });
                    }
                    None => {
                        bound.reorder_rounds = bound.reorder_rounds.saturating_add(1);
                        bound.phase = Phase::Misordered {
                            front: target.in_front,
                        };
                        self.notes.push(Note::Misordered {
                            target: target.id,
                            front: target.in_front,
                        });
                    }
                }
                continue;
            }
            bound.phase = Phase::Shown {
                corrected_at: now,
                tries: tries + 1,
            };
            if misplaced.is_some() {
                // 在屏幕上，但位置或大小和目标对不上：只重新摆，不重建。
                actions.push(Action::Place {
                    slot: index,
                    target: target.id,
                    bounds: target.bounds,
                });
                self.tally.realigned += 1;
            } else {
                // 位置对，但不在目标的正上方（或者干脆不在屏幕上）：重新排。
                actions.push(Action::Raise {
                    slot: index,
                    target: target.id,
                });
                self.tally.raised += 1;
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R1: Rect = Rect::new(100.0, 100.0, 800.0, 600.0);
    const R2: Rect = Rect::new(300.0, 200.0, 640.0, 480.0);

    fn target(id: u32, bounds: Rect, in_front: Option<u32>) -> Target {
        Target {
            id,
            bounds,
            in_front,
        }
    }

    /// 让第一个目标的边框就位：建、报编号、等停稳、摆上去。
    fn settled(tracker: &mut Tracker, target_id: u32, bounds: Rect, border_id: u32) -> u64 {
        let seen = [target(target_id, bounds, None)];
        assert_eq!(tracker.observe(0, &seen, &[]), [Action::Create { slot: 0 }]);
        tracker.created(0, border_id);
        assert_eq!(
            tracker.observe(SETTLE_MS, &seen, &[]),
            [Action::Place {
                slot: 0,
                target: target_id,
                bounds
            }]
        );
        SETTLE_MS
    }

    fn window(id: u32, pid: i32, layer: i32, bounds: Rect) -> WindowInfo {
        WindowInfo {
            id,
            pid,
            owner: String::new(),
            layer,
            bounds,
            alpha: 1.0,
            on_screen: true,
        }
    }

    #[test]
    fn only_real_windows_of_the_process_are_targets() {
        let small = Rect::new(0.0, 34.0, 1710.0, 32.0);
        let mut invisible = window(7, 10, 0, R1);
        invisible.alpha = 0.0;
        let list = [
            window(1, 99, 25, Rect::new(0.0, 0.0, 1710.0, 34.0)), // 别人的菜单栏
            window(2, 10, 0, small),                              // 我们进程的小条
            window(3, 10, 0, R1),                                 // 主窗口
            window(4, 10, 3, R2),                                 // 浮动面板
            window(5, 99, 0, R2),                                 // 别的进程的窗口
            window(6, 10, 0, R2),                                 // 第二个窗口
            invisible,
        ];
        assert_eq!(
            targets(&list, 10, &[]),
            [target(3, R1, Some(2)), target(6, R2, Some(5))]
        );
        assert_eq!(targets(&list, 11, &[]), []);
        // 排在最前面的目标，前面没有别的窗口。
        assert_eq!(targets(&list[2..3], 10, &[]), [target(3, R1, None)]);
    }

    #[test]
    fn a_window_that_has_a_border_keeps_it_as_a_thumbnail() {
        // 调度中心里的缩略图：比平时的下限小。
        let thumbnail = Rect::new(1286.0, 484.0, 150.0, 100.0);
        let speck = Rect::new(10.0, 10.0, 40.0, 20.0);
        let list = [window(3, 10, 0, thumbnail), window(6, 10, 0, speck)];
        // 没画过边框的小窗口（提示条、菜单）照旧不算。
        assert_eq!(targets(&list, 10, &[]), []);
        // 画着边框的缩小了还算；小到看不见的不算。
        assert_eq!(targets(&list, 10, &[3, 6]), [target(3, thumbnail, None)]);
    }

    #[test]
    fn a_window_filling_its_display_is_recognised() {
        let laptop = Rect::new(0.0, 0.0, 1710.0, 1107.0);
        let external = Rect::new(1710.0, -100.0, 1920.0, 1080.0);
        let displays = [laptop, external];
        // 带刘海的屏上全屏：窗口从刘海那一条下面开始。
        assert!(fills_a_display(
            Rect::new(0.0, 34.0, 1710.0, 1073.0),
            &displays
        ));
        // 外接屏上全屏：整块屏。
        assert!(fills_a_display(external, &displays));
        // 普通窗口、贴着左半边的窗口、只是很宽的窗口：都不是。
        assert!(!fills_a_display(
            Rect::new(100.0, 100.0, 800.0, 600.0),
            &displays
        ));
        assert!(!fills_a_display(
            Rect::new(0.0, 34.0, 855.0, 1073.0),
            &displays
        ));
        assert!(!fills_a_display(
            Rect::new(0.0, 300.0, 1710.0, 807.0),
            &displays
        ));
        assert!(!fills_a_display(laptop, &[]));
    }

    #[test]
    fn a_new_target_gets_a_border_once_it_has_stood_still() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let seen = [target(1, R1, None)];
        assert_eq!(tracker.observe(0, &seen, &[]), [Action::Create { slot: 0 }]);
        tracker.created(0, 50);
        assert!(tracker.unsettled());
        // 还没到时候。
        assert_eq!(tracker.observe(SETTLE_MS - 1, &seen, &[]), []);
        assert_eq!(
            tracker.observe(SETTLE_MS, &seen, &[]),
            [Action::Place {
                slot: 0,
                target: 1,
                bounds: R1
            }]
        );
        assert!(!tracker.unsettled());
        assert_eq!(tracker.shown(), 1);
        // 就位之后，一切都对：什么都不做。
        let in_place = [target(1, R1, Some(50))];
        assert_eq!(tracker.observe(5000, &in_place, &[(50, R1)]), []);
        assert_eq!(tracker.observe(60_000, &in_place, &[(50, R1)]), []);
    }

    #[test]
    fn while_the_target_moves_the_border_is_hidden_and_comes_back_when_it_stops() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let mut now = settled(&mut tracker, 1, R1, 50);
        // 拖动：每一拍位置都不一样。只在第一拍收起来一次。
        let mut hides = 0;
        let mut at = R1;
        for step in 1..=20 {
            now += 16;
            at = Rect::new(R1.x + 10.0 * f64::from(step), R1.y, R1.w, R1.h);
            let actions = tracker.observe(now, &[target(1, at, Some(50))], &[(50, R1)]);
            hides += actions
                .iter()
                .filter(|action| matches!(action, Action::Hide { .. }))
                .count();
            assert!(
                actions
                    .iter()
                    .all(|action| matches!(action, Action::Hide { slot: 0 })),
                "{actions:?}"
            );
        }
        assert_eq!(hides, 1);
        assert!(tracker.unsettled());
        // 停下来，但还不够久。
        assert_eq!(
            tracker.observe(now + SETTLE_MS - 1, &[target(1, at, None)], &[]),
            []
        );
        // 够久了：摆到新位置。
        assert_eq!(
            tracker.observe(now + SETTLE_MS, &[target(1, at, None)], &[]),
            [Action::Place {
                slot: 0,
                target: 1,
                bounds: at
            }]
        );
        let tally = tracker.tally();
        assert_eq!((tally.created, tally.placed, tally.hidden), (1, 2, 1));
    }

    #[test]
    fn a_border_that_is_no_longer_right_above_its_target_is_raised_not_rebuilt() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let now = settled(&mut tracker, 1, R1, 50);
        // 目标被点到了最前面，边框落在了它后面。刚摆过，先不纠正。
        let covered = [target(1, R1, None)];
        assert_eq!(tracker.observe(now + 10, &covered, &[(50, R1)]), []);
        assert_eq!(
            tracker.observe(now + CORRECT_EVERY_MS, &covered, &[(50, R1)]),
            [Action::Raise { slot: 0, target: 1 }]
        );
        // 排上去了：一切都对，之后什么都不做。
        let fine = [target(1, R1, Some(50))];
        for tick in 1..=100u64 {
            let at = now + CORRECT_EVERY_MS + tick * 500;
            assert_eq!(tracker.observe(at, &fine, &[(50, R1)]), []);
        }
        assert_eq!(tracker.tally().raised, 1);
        assert_eq!(tracker.tally().created, 1);
        assert_eq!(tracker.take_notes(), []);
    }

    #[test]
    fn raising_that_never_works_is_given_up_until_the_order_changes() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let now = settled(&mut tracker, 1, R1, 50);
        // 不管怎么排，目标前面总是别的窗口（77）。
        let stubborn = [target(1, R1, Some(77))];
        let mut raises = 0;
        for tick in 0..=1000u64 {
            let at = now + CORRECT_EVERY_MS + tick * 16;
            for action in tracker.observe(at, &stubborn, &[(50, R1)]) {
                assert_eq!(action, Action::Raise { slot: 0, target: 1 });
                raises += 1;
            }
        }
        // 限速地试了几次就不试了，边框留在原处，记一笔。
        assert_eq!(raises, usize::from(MAX_CORRECTIONS));
        assert_eq!(tracker.shown(), 1);
        assert_eq!(
            tracker.take_notes(),
            [Note::Misordered {
                target: 1,
                front: Some(77)
            }]
        );
        assert_eq!(tracker.tally().given_up, 1);
        // 目标前面换了别的窗口：再试，这回排上去了。
        let later = now + 100_000;
        assert_eq!(
            tracker.observe(later, &[target(1, R1, Some(88))], &[(50, R1)]),
            [Action::Raise { slot: 0, target: 1 }]
        );
        assert_eq!(
            tracker.observe(later + 500, &[target(1, R1, Some(50))], &[(50, R1)]),
            []
        );
        assert_eq!(tracker.pool_size(), 1);
        assert_eq!(tracker.tally().created, 1);
    }

    #[test]
    fn retrying_the_order_stops_after_a_few_rounds_until_the_target_moves() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let start = settled(&mut tracker, 1, R1, 50);
        // 目标前面的窗口换个不停（一条条通知横幅那样），边框怎么排都排不上去。
        let mut raises = 0;
        let mut at = start;
        for front in 100..400u32 {
            let stubborn = [target(1, R1, Some(front))];
            for _ in 0..200 {
                at += 16;
                raises += tracker.observe(at, &stubborn, &[(50, R1)]).len();
            }
        }
        // 每一轮试几次，试够几轮就停，不跟着别人的窗口没完没了。
        let rounds = usize::from(MAX_REORDER_ROUNDS);
        assert_eq!(raises, rounds * usize::from(MAX_CORRECTIONS));
        assert_eq!(tracker.take_notes().len(), rounds);
        assert_eq!(tracker.shown(), 1);
        // 目标自己动了：从头再来。
        let moved = Rect::new(R1.x + 30.0, R1.y, R1.w, R1.h);
        let elsewhere = [target(1, moved, Some(999))];
        assert_eq!(
            tracker.observe(at + 16, &elsewhere, &[(50, R1)]),
            [Action::Hide { slot: 0 }]
        );
        let mut again = 0;
        for tick in 0..400u64 {
            for action in tracker.observe(at + 32 + tick * 16, &elsewhere, &[(50, moved)]) {
                if action == (Action::Raise { slot: 0, target: 1 }) {
                    again += 1;
                }
            }
        }
        assert_eq!(again, usize::from(MAX_CORRECTIONS));
    }

    #[test]
    fn a_border_found_in_the_wrong_place_is_put_back_not_rebuilt() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let now = settled(&mut tracker, 1, R1, 50);
        let off = Rect::new(R1.x + 40.0, R1.y, R1.w, R1.h);
        let seen = [target(1, R1, Some(50))];
        // 边框的实际位置和目标对不上：重新摆到目标的位置上。不销毁、不新建。
        assert_eq!(
            tracker.observe(now + CORRECT_EVERY_MS, &seen, &[(50, off)]),
            [Action::Place {
                slot: 0,
                target: 1,
                bounds: R1
            }]
        );
        // 这回对了。
        assert_eq!(
            tracker.observe(now + 2 * CORRECT_EVERY_MS, &seen, &[(50, R1)]),
            []
        );
        assert_eq!(tracker.tally().realigned, 1);
        assert_eq!(tracker.tally().created, 1);
        assert_eq!(tracker.take_notes(), []);
    }

    #[test]
    fn a_border_that_can_never_be_aligned_is_hidden_and_logged_once() {
        // 锁屏期间实测到的情况：窗口服务器报的位置是缩小到 0.9 倍之后的，边框照它摆，自己也被缩一次，
        // 永远对不上。对不上就拆掉重建的做法，在这种时候会无休止地建窗口。
        let mut tracker = Tracker::new(MAX_BORDERS);
        let now = settled(&mut tracker, 1, R1, 50);
        let off = Rect::new(R1.x * 0.9 + 85.0, R1.y * 0.9 + 55.0, R1.w * 0.9, R1.h * 0.9);
        let seen = [target(1, R1, Some(50))];
        let (mut places, mut hides) = (0, 0);
        for tick in 0..=5000u64 {
            let at = now + CORRECT_EVERY_MS + tick * 16;
            for action in tracker.observe(at, &seen, &[(50, off)]) {
                match action {
                    Action::Place { slot: 0, .. } => places += 1,
                    Action::Hide { slot: 0 } => hides += 1,
                    other => panic!("{other:?}"),
                }
            }
        }
        // 80 秒里一共只动了这么几下，然后就安静了。
        assert_eq!(places, usize::from(MAX_CORRECTIONS));
        assert_eq!(hides, 1);
        assert_eq!(tracker.shown(), 0);
        assert!(!tracker.unsettled());
        assert_eq!(
            tracker.take_notes(),
            [Note::Misplaced {
                target: 1,
                wanted: R1,
                actual: off
            }]
        );
        assert_eq!(tracker.tally().created, 1);
        assert_eq!(tracker.pool_size(), 1);
        // 目标动了：从头再来，还是那一个边框窗口。
        let later = now + 200_000;
        assert_eq!(tracker.observe(later, &[target(1, R2, None)], &[]), []);
        assert_eq!(
            tracker.observe(later + SETTLE_MS, &[target(1, R2, None)], &[]),
            [Action::Place {
                slot: 0,
                target: 1,
                bounds: R2
            }]
        );
        assert_eq!(tracker.tally().created, 1);
    }

    #[test]
    fn a_closed_target_frees_its_border_for_the_next_one() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let now = settled(&mut tracker, 1, R1, 50);
        // 目标没了（关掉、最小化、换到别的空间）：收起来。
        assert_eq!(
            tracker.observe(now + 500, &[], &[(50, R1)]),
            [Action::Hide { slot: 0 }]
        );
        assert_eq!(tracker.shown(), 0);
        assert_eq!(tracker.observe(now + 1000, &[], &[]), []);
        // 又来一个目标（另一个窗口，或者原来那个回来了）：用回同一个边框窗口，不新建。
        let again = [target(2, R2, None)];
        assert_eq!(tracker.observe(now + 2000, &again, &[]), []);
        assert_eq!(
            tracker.observe(now + 2000 + SETTLE_MS, &again, &[]),
            [Action::Place {
                slot: 0,
                target: 2,
                bounds: R2
            }]
        );
        assert_eq!(tracker.pool_size(), 1);
        assert_eq!(tracker.tally().created, 1);
    }

    #[test]
    fn opening_and_closing_windows_forever_never_grows_the_pool() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let mut now = 0;
        let mut next_border = 500;
        // 一千轮：每轮开两三个新窗口，过一会儿全关掉。
        for round in 0..1000u32 {
            let count = 2 + (round % 2);
            let seen: Vec<Target> = (0..count)
                .map(|n| target(round * 10 + n + 1, R1, None))
                .collect();
            for _ in 0..3 {
                now += SETTLE_MS;
                for action in tracker.observe(now, &seen, &[]) {
                    if let Action::Create { slot } = action {
                        tracker.created(slot, next_border);
                        next_border += 1;
                    }
                }
            }
            assert_eq!(tracker.shown(), count as usize);
            now += 100;
            tracker.observe(now, &[], &[]);
            assert_eq!(tracker.shown(), 0);
        }
        assert_eq!(tracker.pool_size(), 3);
        assert_eq!(tracker.tally().created, 3);
    }

    #[test]
    fn more_targets_than_the_cap_leave_the_extra_ones_without_a_border() {
        let mut tracker = Tracker::new(2);
        let seen: Vec<Target> = (1..=5).map(|id| target(id, R1, None)).collect();
        let created = tracker.observe(0, &seen, &[]);
        assert_eq!(
            created,
            [Action::Create { slot: 0 }, Action::Create { slot: 1 }]
        );
        tracker.created(0, 50);
        tracker.created(1, 51);
        let placed = tracker.observe(SETTLE_MS, &seen, &[]);
        assert_eq!(placed.len(), 2);
        assert!(
            placed
                .iter()
                .all(|action| matches!(action, Action::Place { target: 1 | 2, .. }))
        );
        // 两个边框各就各位之后，一直没有别的动作。
        let mut in_place = seen.clone();
        in_place[0].in_front = Some(50);
        in_place[1].in_front = Some(51);
        for tick in 2..50 {
            let actions = tracker.observe(SETTLE_MS * tick, &in_place, &[(50, R1), (51, R1)]);
            assert_eq!(actions, []);
        }
        assert_eq!(tracker.pool_size(), 2);
        assert_eq!(tracker.tally().created, 2);
        // “不够用”只在开始的那一刻记一笔，不是每次观察都记。
        assert_eq!(
            tracker.take_notes(),
            [Note::Overflow { targets: 5, cap: 2 }]
        );
        // 前面的关掉一个，后面排队的就用上了。
        let fewer: Vec<Target> = in_place[1..].to_vec();
        let mut actions = tracker.observe(100_000, &fewer, &[(50, R1), (51, R1)]);
        actions.extend(tracker.observe(100_000 + SETTLE_MS, &fewer, &[(51, R1)]));
        assert!(actions.contains(&Action::Hide { slot: 0 }), "{actions:?}");
        assert!(
            actions.contains(&Action::Place {
                slot: 0,
                target: 3,
                bounds: R1
            }),
            "{actions:?}"
        );
        assert_eq!(tracker.pool_size(), 2);
    }

    #[test]
    fn standing_down_hides_everything_and_keeps_the_pool() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let now = settled(&mut tracker, 1, R1, 50);
        assert_eq!(tracker.stand_down(), [Action::Hide { slot: 0 }]);
        assert_eq!(tracker.stand_down(), []);
        assert_eq!(tracker.shown(), 0);
        assert_eq!(tracker.pool_size(), 1);
        // 回来之后：等它停稳，摆回去，还是那个边框窗口。
        let seen = [target(1, R1, None)];
        assert_eq!(tracker.observe(now + 9000, &seen, &[]), []);
        assert_eq!(
            tracker.observe(now + 9000 + SETTLE_MS, &seen, &[]),
            [Action::Place {
                slot: 0,
                target: 1,
                bounds: R1
            }]
        );
        assert_eq!(tracker.tally().created, 1);
    }

    #[test]
    fn two_windows_each_keep_their_own_border() {
        let mut tracker = Tracker::new(MAX_BORDERS);
        let seen = [target(1, R1, None), target(2, R2, Some(1))];
        let created = tracker.observe(0, &seen, &[]);
        assert_eq!(
            created,
            [Action::Create { slot: 0 }, Action::Create { slot: 1 }]
        );
        tracker.created(0, 50);
        tracker.created(1, 51);
        assert_eq!(tracker.observe(SETTLE_MS, &seen, &[]).len(), 2);
        // 叠放次序：边框 50、目标 1、边框 51、目标 2。都对，什么都不做。
        let stacked = [target(1, R1, Some(50)), target(2, R2, Some(51))];
        let borders = [(50, R1), (51, R2)];
        assert_eq!(tracker.observe(10_000, &stacked, &borders), []);
        // 只动第二个窗口：只有它的边框收起来。
        let moved = Rect::new(R2.x + 50.0, R2.y, R2.w, R2.h);
        assert_eq!(
            tracker.observe(
                10_016,
                &[target(1, R1, Some(50)), target(2, moved, Some(51))],
                &borders
            ),
            [Action::Hide { slot: 1 }]
        );
    }
}
