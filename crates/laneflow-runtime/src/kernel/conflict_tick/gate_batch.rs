//! P5 无资源门决定。只有追加失败的串行批次需要二次枚举。
use super::decision::{ConflictDecision, GateMotion};
use super::schedule::free_gate_decisions;
use crate::StepError;
use crate::kernel::motion_updates::MotionUpdates;
use crate::kernel::phase::StepReadView;

/// 串行在首次拒绝前直接追加。并行已知总长，一次准备后才开始拼接。
pub(super) struct GateBatch {
    prefix: usize,
    missing: usize,
    #[cfg(test)]
    initial_capacity: usize,
}

impl GateBatch {
    #[cfg_attr(
        not(test),
        expect(clippy::ptr_arg, reason = "测试构建需在同一入口缩减余量并记录实际容量")
    )]
    pub(super) fn new(out: &mut Vec<ConflictDecision>) -> Self {
        #[cfg(test)]
        if let Some(spare) = GATE_GROWTH.get().spare {
            out.shrink_to(out.len() + spare);
        }
        Self {
            prefix: out.len(),
            missing: 0,
            #[cfg(test)]
            initial_capacity: out.capacity(),
        }
    }

    #[inline]
    pub(super) fn push(&mut self, out: &mut Vec<ConflictDecision>, decision: ConflictDecision) {
        if out.len() == out.capacity() && (self.missing != 0 || !grow(out, 1)) {
            // 饱和值也超过该非零大小元素的 Vec 上限，在整批判定点统一失败。
            self.missing = self.missing.saturating_add(1);
            return;
        }
        out.push(decision);
    }

    /// 已知长度的申请失败后不再分行申请，错误等到所有行检查通过再公开。
    pub(super) fn prepare(
        &self,
        out: &mut Vec<ConflictDecision>,
        additional: Option<usize>,
    ) -> bool {
        additional.is_some_and(|n| {
            n <= out.capacity() - out.len()
                || grow(out, n)
                || (out
                    .len()
                    .checked_add(n)
                    .is_some_and(|needed| needed < out.capacity().saturating_mul(2).max(4))
                    && exact(out, n))
        })
    }

    #[cfg(test)]
    pub(super) fn check_required(&self, len: usize, additional: usize) -> Result<(), StepError> {
        let required = len.saturating_add(additional);
        if required > self.initial_capacity {
            let failed = GATE_GROWTH.with(|state| {
                let mut probe = state.get();
                probe.required += 1;
                probe.last = [self.prefix, len, required, self.initial_capacity];
                state.set(probe);
                probe.fail_required
            });
            if failed || crate::kernel::conflict::check_allocation_failpoint().is_err() {
                return Err(StepError::ConflictScratchAllocFailed);
            }
        }
        Ok(())
    }

    #[inline]
    pub(super) fn finish(
        self,
        read: StepReadView<'_>,
        updates: &MotionUpdates,
        out: &mut Vec<ConflictDecision>,
    ) -> Result<(), StepError> {
        #[cfg(test)]
        self.check_required(out.len(), self.missing)?;
        if self.missing == 0 {
            return Ok(());
        }
        self.refill(read, updates, out)
    }

    /// 只读取冻结的运动、路线和信号。按发射位置跨过已写前缀，保留联合裁决。
    #[cold]
    #[inline(never)]
    fn refill(
        self,
        read: StepReadView<'_>,
        updates: &MotionUpdates,
        out: &mut Vec<ConflictDecision>,
    ) -> Result<(), StepError> {
        let required = out
            .len()
            .checked_add(self.missing)
            .ok_or(StepError::ConflictScratchAllocFailed)?;
        if !exact(out, self.missing) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        let mut skip = out.len() - self.prefix;
        for &resource in updates.resource_rows() {
            let row = updates.row(resource.index(), &read.committed.vehicles);
            let fields = GateMotion {
                handle: row.source.handle(),
                route: row.source.route(),
                profile: row.source.profile(),
                previous: row.source.position(),
                next: row.position(),
            };
            free_gate_decisions(read, fields, resource.sequence, |decision| {
                if skip > 0 {
                    skip -= 1;
                } else if out.len() < required {
                    out.push(decision);
                } else {
                    return Err(StepError::ConflictInvariantViolation);
                }
                Ok(())
            })?;
        }
        if out.len() != required {
            return Err(StepError::ConflictInvariantViolation);
        }
        Ok(())
    }
}

#[cold]
fn grow<T>(out: &mut Vec<T>, n: usize) -> bool {
    #[cfg(test)]
    {
        let mut probe = GATE_GROWTH.get();
        probe.growth += 1;
        GATE_GROWTH.set(probe);
        if probe.deny_growth {
            return false;
        }
    }
    out.try_reserve(n).is_ok()
}

#[cold]
fn exact<T>(out: &mut Vec<T>, n: usize) -> bool {
    #[cfg(test)]
    {
        let mut probe = GATE_GROWTH.get();
        probe.exact += 1;
        probe.additional = n;
        GATE_GROWTH.set(probe);
        if probe.deny_exact {
            return false;
        }
    }
    out.try_reserve_exact(n).is_ok()
}

#[cfg(test)]
#[derive(Default, Debug, Clone, Copy)]
pub(crate) struct GateGrowth {
    pub(crate) spare: Option<usize>,
    pub(crate) bad_row: Option<usize>,
    pub(crate) deny_growth: bool,
    pub(crate) deny_exact: bool,
    pub(crate) fail_required: bool,
    pub(crate) growth: usize,
    pub(crate) exact: usize,
    pub(crate) additional: usize,
    pub(crate) required: usize,
    pub(crate) last: [usize; 4],
}

#[cfg(test)]
thread_local! {
    pub(crate) static GATE_GROWTH: core::cell::Cell<GateGrowth> = core::cell::Cell::default();
}

#[test]
fn prepared_gate_batch_reserves_from_len_and_preserves_joint_prefix() {
    use crate::TickInput;
    let mut world = crate::kernel::waiting::tests::multi_gate_world(5);
    for _ in 0..64 {
        world.step(TickInput::new(100)).unwrap();
        if !world.latest_conflict_decisions().is_empty() {
            break;
        }
    }
    let decision = world.latest_conflict_decisions()[0];
    let mut values = Vec::with_capacity(4);
    values.resize(3, decision);
    GATE_GROWTH.set(GateGrowth {
        deny_growth: true,
        ..Default::default()
    });
    let batch = GateBatch::new(&mut values);
    assert!(batch.prepare(&mut values, Some(0)));
    assert!(batch.prepare(&mut values, Some(1)));
    assert!(!batch.prepare(&mut values, None));
    assert!(batch.prepare(&mut values, Some(2)));
    assert!(values.capacity() >= 5);
    assert_eq!(values, [decision; 3]);
    let growth = GATE_GROWTH.take();
    assert_eq!((growth.growth, growth.exact, growth.additional), (1, 1, 2));
}
