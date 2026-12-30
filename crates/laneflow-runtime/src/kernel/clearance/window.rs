//! 信号窗口只从授权拍的方案求出。工具记录既不参与选择，也不参与逐拍放行。
use laneflow_static_contract::{
    ManeuverGateOrdinal, NetworkRevisionId, SignalAspect, SignalGroupOrdinal, StableId128,
};
use laneflow_static_network::SharedNetworkRevision;

use super::ClearanceError;
use ClearanceError::Window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClearanceWindow {
    pub(crate) revision: NetworkRevisionId,
    pub(crate) controller: StableId128,
    pub(crate) group: StableId128,
    pub(crate) phase: StableId128,
    /// 相对授权拍初。黄灯可能早于模拟零点。
    pub(crate) yellow_start_ms: i64,
    pub(crate) yellow_end_ms: i64,
    /// 模拟时钟绝对值，包含该控制器随后连续全红。
    pub(crate) deadline_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClearanceWindows {
    pub(crate) original: ClearanceWindow,
    pub(crate) tightest: Option<ClearanceWindow>,
}

pub(super) fn authorization_ms(tick: u64, step_ms: u64) -> Option<u64> {
    tick.checked_sub(1)?
        .checked_mul(step_ms)
        .filter(|_| step_ms != 0)
}

impl ClearanceWindows {
    pub(crate) fn validate(self, acquired_tick: u64, step_ms: u64) -> bool {
        let Some(time) = authorization_ms(acquired_tick, step_ms) else {
            return false;
        };
        let valid = |w: ClearanceWindow| {
            // 控制器可有非整拍偏移。整拍约束属于两段时长，不属于各自的端点。
            let step = i128::from(step_ms);
            let yellow = i128::from(w.yellow_end_ms) - i128::from(w.yellow_start_ms);
            let deadline = i128::from(w.deadline_ms) - i128::from(time);
            let red = deadline - i128::from(w.yellow_end_ms);
            // 授权至全红结束，加上授权前已过的黄灯，至多占用控制器的一个合法周期。
            // 授权时即使只剩 1 ms 绿灯，控制器也至少要为该相位安排一整拍。
            let span = deadline - i128::from(w.yellow_start_ms.min(0));
            let longest_cycle = 9_007_199_254_740_991_i128 / step * step;
            yellow > 0
                && yellow % step == 0
                && red >= 0
                && red % step == 0
                && span <= longest_cycle
                && w.yellow_end_ms > 0
                && time.checked_add(step_ms).is_some()
        };
        valid(self.original)
            && self.tightest.is_none_or(|tight| {
                valid(tight)
                    && tight.deadline_ms < self.original.deadline_ms
                    && tight.revision != self.original.revision
            })
    }

    pub(crate) fn deadline(self) -> u64 {
        self.tightest.unwrap_or(self.original).deadline_ms
    }

    /// 当前修订的窗口可以重算。历史值只能按保存的事实核对，不能拿当前方案重建。
    pub(super) fn check_current(self, current: ClearanceWindow) -> Result<(), ClearanceError> {
        if self.deadline() > current.deadline_ms
            || [Some(self.original), self.tightest]
                .into_iter()
                .flatten()
                .any(|saved| saved.revision == current.revision && saved != current)
        {
            return Err(Window);
        }
        Ok(())
    }

    pub(super) fn project(mut self, target: ClearanceWindow) -> Result<Self, ClearanceError> {
        // 回到曾经使用的修订时，先核对该修订的原值，再决定是否补记更紧期限。
        if [Some(self.original), self.tightest]
            .into_iter()
            .flatten()
            .any(|old| old.revision == target.revision && old != target)
        {
            return Err(Window);
        }
        if target.deadline_ms < self.deadline() {
            self.tightest = Some(target);
        }
        self.check_current(target)?;
        Ok(self)
    }
}

#[derive(Clone, Copy)]
struct Phase {
    duration: u64,
    aspect: SignalAspect,
    all_red: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RelativeWindow {
    pub(super) start: i64,
    pub(super) end: i64,
    pub(super) deadline: u64,
}

/// 从相位内的某个时刻计算偏移。扫描每段至多一个周期，跨周期合并相邻同色。
fn offsets(
    len: usize,
    at: usize,
    elapsed: u64,
    phase: impl Fn(usize) -> Option<Phase>,
) -> Result<Option<RelativeWindow>, ClearanceError> {
    use SignalAspect::{Green, Red, Yellow};
    let active = phase(at).ok_or(Window)?;
    if at >= len || elapsed >= active.duration {
        return Err(Window);
    }
    if active.aspect == Red {
        return Ok(None);
    }
    let next = |i: usize| if i + 1 == len { 0 } else { i + 1 };
    let prev = |i: usize| if i == 0 { len - 1 } else { i - 1 };
    let mut first = at;
    let mut start = -i128::from(elapsed);
    match active.aspect {
        Green => {
            for _ in 0..len {
                let current = phase(first).ok_or(Window)?;
                if current.aspect != Green {
                    break;
                }
                start += i128::from(current.duration);
                first = next(first);
            }
            if phase(first).ok_or(Window)?.aspect != Yellow {
                return Err(Window);
            }
        }
        Yellow => {
            for _ in 0..len {
                let preceding = phase(prev(first)).ok_or(Window)?;
                if preceding.aspect != Yellow {
                    break;
                }
                first = prev(first);
                if first == at {
                    return Err(Window);
                }
                start -= i128::from(preceding.duration);
            }
        }
        _ => return Err(Window),
    }
    let mut end = start;
    let mut i = first;
    for _ in 0..len {
        let part = phase(i).ok_or(Window)?;
        if part.aspect != Yellow {
            break;
        }
        end += i128::from(part.duration);
        i = next(i);
    }
    if end <= 0 || i == first {
        return Err(Window);
    }
    let mut deadline = end;
    for _ in 0..len {
        let part = phase(i).ok_or(Window)?;
        if !part.all_red {
            break;
        }
        deadline += i128::from(part.duration);
        i = next(i);
    }
    Ok(Some(RelativeWindow {
        start: i64::try_from(start).map_err(|_| Window)?,
        end: i64::try_from(end).map_err(|_| Window)?,
        deadline: u64::try_from(deadline).map_err(|_| Window)?,
    }))
}

pub(super) fn phase_window(
    revision: &SharedNetworkRevision,
    group: SignalGroupOrdinal,
    at: usize,
    elapsed: u64,
) -> Result<Option<RelativeWindow>, ClearanceError> {
    let relations = revision.traffic().relations();
    let controller = relations.signal_group(group).ok_or(Window)?.controller();
    let view = relations.signal_controller(controller).ok_or(Window)?;
    let phases = view.phases();
    offsets(phases.len(), at, elapsed, |i| {
        let phase = relations.signal_phase(*phases.get(i)?)?;
        // 与 fill_signal_aspects 一致，未点亮的组为红灯。
        let mut aspect = SignalAspect::Red;
        let mut all_red = true;
        for (g, value) in phase.states() {
            if group == g {
                aspect = value;
            }
            all_red &= value == SignalAspect::Red;
        }
        Some(Phase {
            duration: phase.duration_ms(),
            aspect,
            all_red,
        })
    })
}

pub(super) fn for_gate(
    revision: &SharedNetworkRevision,
    gate: ManeuverGateOrdinal,
    time_ms: u64,
) -> Result<Option<ClearanceWindow>, ClearanceError> {
    let relations = revision.traffic().relations();
    let group = relations.gate_signal_group(gate).ok_or(Window)?;
    let controller = relations.signal_group(group).ok_or(Window)?.controller();
    let view = relations.signal_controller(controller).ok_or(Window)?;
    let index =
        crate::kernel::world::controller_phase_index(relations, view, time_ms).ok_or(Window)?;
    let phase = *view.phases().get(index).ok_or(Window)?;
    let position = u64::try_from(
        (u128::from(time_ms) + u128::from(view.offset_ms())) % u128::from(view.cycle_ms()),
    )
    .map_err(|_| Window)?;
    let current = relations.signal_phase(phase).ok_or(Window)?;
    let elapsed = position
        .checked_sub(
            current
                .end_offset_ms()
                .checked_sub(current.duration_ms())
                .ok_or(Window)?,
        )
        .ok_or(Window)?;
    let Some(span) = phase_window(revision, group, index, elapsed)? else {
        return Ok(None);
    };
    let ids = revision.identity();
    Ok(Some(ClearanceWindow {
        revision: revision.network_revision(),
        controller: ids.stable_id(controller).ok_or(Window)?.into_untyped(),
        group: ids.stable_id(group).ok_or(Window)?.into_untyped(),
        phase: ids.stable_id(phase).ok_or(Window)?.into_untyped(),
        yellow_start_ms: span.start,
        yellow_end_ms: span.end,
        deadline_ms: time_ms.checked_add(span.deadline).ok_or(Window)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClearanceError, VehicleHandle};
    use laneflow_static_contract::{
        Sha256Digest,
        SignalAspect::{Green, Red, Yellow},
    };

    fn cycle(
        phases: &[(SignalAspect, u64, bool)],
        index: usize,
        elapsed: u64,
    ) -> Result<Option<RelativeWindow>, ClearanceError> {
        offsets(phases.len(), index, elapsed, |i| {
            let &(aspect, duration, all_red) = phases.get(i)?;
            Some(Phase {
                duration,
                aspect,
                all_red,
            })
        })
    }

    #[test]
    fn clearance_zero_and_cross_cycle_boundaries_use_the_whole_run() {
        let plan = [
            (Yellow, 400, false),
            (Red, 300, true),
            (Red, 200, true),
            (Red, 500, false),
            (Green, 2_000, false),
            (Green, 1_000, false),
            (Yellow, 600, false),
        ];
        // 模拟时钟零点已进入第二段黄灯。另一个组亮灯时，本组虽红也不能再算全红。
        assert_eq!(
            cycle(&plan, 0, 125),
            Ok(Some(RelativeWindow {
                start: -725,
                end: 275,
                deadline: 775
            }))
        );
        assert_eq!(
            cycle(&plan, 4, 1900),
            Ok(Some(RelativeWindow {
                start: 1100,
                end: 2100,
                deadline: 2600
            }))
        );
        assert_eq!(
            cycle(&plan, 6, 0),
            Ok(Some(RelativeWindow {
                start: 0,
                end: 1000,
                deadline: 1500
            }))
        );
        assert_eq!(cycle(&plan, 1, 0), Ok(None));
        assert_eq!(
            cycle(&[(Green, 100, false), (Yellow, 100, false)], 1, 0),
            Ok(Some(RelativeWindow {
                start: 0,
                end: 100,
                deadline: 100
            }))
        );
        assert_eq!(
            cycle(&[(Green, 100, false), (Red, 100, true)], 0, 0),
            Err(Window)
        );
        assert_eq!(
            cycle(&[(Yellow, 100, false), (Yellow, 200, false)], 0, 0),
            Err(Window)
        );
        assert_eq!(
            cycle(&[(Green, u64::MAX, false), (Yellow, 100, false)], 0, 0),
            Err(Window)
        );
        assert_eq!(authorization_ms(0, 100), None);
        assert_eq!(authorization_ms(1, 100), Some(0));
        assert_eq!(authorization_ms(u64::MAX, 2), None);
    }

    fn record(revision: u8, deadline_ms: u64) -> ClearanceWindow {
        ClearanceWindow {
            revision: NetworkRevisionId::from_digest(Sha256Digest::from_bytes([revision; 32])),
            controller: StableId128::from_bytes([1; 16]),
            group: StableId128::from_bytes([2; 16]),
            phase: StableId128::from_bytes([3; 16]),
            yellow_start_ms: -100,
            yellow_end_ms: 100,
            deadline_ms,
        }
    }

    #[test]
    fn window_offsets_need_not_be_step_aligned_but_both_durations_must_be() {
        let valid = |start, end, deadline| {
            ClearanceWindows {
                original: ClearanceWindow {
                    yellow_start_ms: start,
                    yellow_end_ms: end,
                    ..record(1, deadline)
                },
                tightest: None,
            }
            .validate(1, 100)
        };
        assert!(valid(-25, 75, 75));
        assert!(valid(-25, 175, 175));
        assert!(valid(-25, 175, 375));
        assert!(!valid(-24, 175, 375));
        assert!(!valid(-25, 175, 376));
        // 期限之前的相对量均为 i64/u64。跨零黄灯的两段各自合法，合计仍可能超限。
        let longest = 9_007_199_254_740_900;
        assert!(valid(-25, 175, longest - 25));
        assert!(!valid(-125, 175, longest - 25));
        assert!(!valid(100, 200, longest + 100));
        assert!(valid(1, 101, longest - 99));
        assert!(!valid(1, 101, longest + 1));
        assert!(!valid(i64::MIN, i64::MAX, u64::MAX));
    }

    #[test]
    fn clearance_same_tick_release_observes_the_earliest_window() {
        let original = record(1, 400);
        let owner = VehicleHandle::new(7, 0);
        let initial = ClearanceWindows {
            original,
            tightest: None,
        };
        let earlier = initial.project(record(2, 200)).unwrap();
        let equal = earlier.project(record(3, 200)).unwrap();
        assert_eq!(equal, earlier);
        let last = equal
            .project(record(4, 100))
            .unwrap()
            .project(record(5, 600))
            .unwrap();
        assert_eq!(last.original, original);
        assert_eq!(last.tightest, Some(record(4, 100)));
        assert!(last.validate(1, 100));
        let mut events = Vec::new();
        last.observe(&mut events, owner, 1, 0, 100, true).unwrap();
        assert!(events.is_empty());
        last.observe(&mut events, owner, 1, 0, 100, false).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, crate::ClearanceEventKind::Overdue);
        events.clear();
        last.observe(&mut events, owner, 1, 0, 101, true).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, crate::ClearanceEventKind::Overdue);
        assert_eq!(events[1].kind, crate::ClearanceEventKind::ClearedLate);
        assert_eq!(initial.check_current(record(2, 200)), Err(Window));
        assert_eq!(earlier.project(record(2, 150)), Err(Window));
        assert!(!last.validate(0, 100));
        assert!(!last.validate(2, 100));
        assert!(
            !ClearanceWindows {
                original,
                tightest: Some(record(3, 400))
            }
            .validate(1, 100)
        );
    }
}
