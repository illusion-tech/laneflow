//! 将近门名单和本拍增量作为一批。串行直接写共享表，并行优先使用池内分段。
use super::{
    ConflictInvariant, ConflictPassageAddress as Address, StepError, StepReadView,
    TARGETS_MAX_PARTS, VehicleHandle, VehicleStatus, collect_vehicle_targets,
};
use crate::kernel::execution::ExecutionResources;

#[cfg(test)]
mod tests;
#[cfg(test)]
use tests::{PROBE, required};

const INVALID: StepError = StepError::ConflictInvariantViolation;
const FULL: StepError = StepError::ConflictScratchAllocFailed;

/// 三条路径使用同一遍历。按源位置重新生成时，不能按地址值跳过重复项。
trait Source: Sync {
    fn visit<E: From<ConflictInvariant>>(
        &self,
        index: usize,
        emit: &mut impl FnMut(Address) -> Result<(), E>,
    ) -> Result<(), E>;
}

pub(super) struct Vehicles<'a> {
    pub(super) read: StepReadView<'a>,
    pub(super) near: &'a [VehicleHandle],
    pub(super) increments: &'a [VehicleHandle],
    pub(super) delta_s: f32,
}

impl Source for Vehicles<'_> {
    #[inline]
    fn visit<E: From<ConflictInvariant>>(
        &self,
        index: usize,
        emit: &mut impl FnMut(Address) -> Result<(), E>,
    ) -> Result<(), E> {
        let vehicle = if index < self.near.len() {
            self.near[index]
        } else {
            self.increments[index - self.near.len()]
        };
        if let Some(state) = self.read.vehicle_state(vehicle)
            && state.status == VehicleStatus::Active
            && self.read.conflict_reservation(vehicle).is_none()
        {
            collect_vehicle_targets(self.read, state, self.delta_s, emit)?;
        }
        Ok(())
    }
}

impl Vehicles<'_> {
    pub(super) fn collect(
        &self,
        execution: Option<&ExecutionResources>,
        out: &mut Vec<Address>,
    ) -> Result<(), StepError> {
        let result = self.collect_raw(execution, out);
        finish(out, result)
    }
    fn collect_raw(
        &self,
        execution: Option<&ExecutionResources>,
        out: &mut Vec<Address>,
    ) -> Result<(), StepError> {
        let total = self.near.len() + self.increments.len();
        let Some(pool) = execution
            .filter(|pool| total >= super::TARGETS_PARALLEL_ROWS && pool.coordinator_parallel())
        else {
            return serial(self, total, out);
        };
        #[cfg(test)]
        let force_count = super::TARGET_PARTS_FAILURE.get();
        pool.install(|| {
            let parts = (pool.dispatch_threads().saturating_mul(4)).min(TARGETS_MAX_PARTS);
            let span = total.div_ceil(parts);
            let parts = total.div_ceil(span);
            #[cfg(test)]
            if force_count {
                return counted(pool, self, total, span, out);
            }
            if let Some(mut buffers) = pool.target_parts() {
                let missing = parts.saturating_sub(buffers.len());
                if missing == 0 || buffers.try_reserve(missing).is_ok() {
                    if missing != 0 {
                        buffers.resize_with(parts, TargetPart::default);
                    }
                    if single(pool, self, total, span, &mut buffers[..parts], out)? {
                        return Ok(());
                    }
                }
            }
            counted(pool, self, total, span, out)
        })
    }
}

fn finish(out: &mut Vec<Address>, result: Result<(), StepError>) -> Result<(), StepError> {
    if result.is_ok() {
        out.sort_unstable();
        out.dedup();
    } else {
        out.clear();
    }
    result
}

#[inline]
fn grow(out: &mut Vec<Address>, additional: usize) -> bool {
    #[cfg(test)]
    if PROBE
        .get()
        .reject_growth(out.len(), out.capacity(), additional, false)
    {
        return false;
    }
    out.try_reserve(additional).is_ok()
}

#[cold]
fn exact(out: &mut Vec<Address>, additional: usize) -> Result<(), StepError> {
    #[cfg(test)]
    if PROBE
        .get()
        .reject_growth(out.len(), out.capacity(), additional, true)
    {
        return Err(FULL);
    }
    out.try_reserve_exact(additional).map_err(|_| FULL)
}

/// 只在遍历和分段交付全部有效后判定真实容量。两条并行路径均从空表开始。
fn prepare(out: &mut Vec<Address>, total: usize) -> Result<(), StepError> {
    debug_assert!(out.is_empty());
    if total <= out.capacity() {
        return Ok(());
    }
    #[cfg(test)]
    required(out.len(), total, out.capacity())?;
    if grow(out, total) {
        return Ok(());
    }
    // 地址为非零大小的小记录，只有摊还请求可能超过实际总长才有必要重试。
    if total < out.capacity().saturating_mul(2).max(4) {
        exact(out, total)
    } else {
        Err(FULL)
    }
}

fn serial(source: &impl Source, total: usize, out: &mut Vec<Address>) -> Result<(), StepError> {
    let mut missing = 0usize;
    for index in 0..total {
        source.visit(index, &mut |address| {
            if out.len() == out.capacity() && (missing != 0 || !grow(out, 1)) {
                // 饱和值超过 Vec<Address> 的最大元素数，保留遍历错误的优先级。
                missing = missing.saturating_add(1);
            } else {
                out.push(address);
            }
            Ok::<_, ConflictInvariant>(())
        })?;
    }
    #[cfg(test)]
    if missing != 0 {
        required(out.len(), out.len().saturating_add(missing), out.capacity())?;
    }
    if missing != 0 {
        complete_suffix(source, total, out, missing)?;
    }
    Ok(())
}

/// 正常写入不保存断点。仅在首次拒绝后按实际缺失量准备，再跳过已写前缀。
#[cold]
fn complete_suffix(
    source: &impl Source,
    total: usize,
    out: &mut Vec<Address>,
    missing: usize,
) -> Result<(), StepError> {
    let mut skip = out.len();
    let required = skip.checked_add(missing).ok_or(FULL)?;
    exact(out, missing)?;
    for index in 0..total {
        source.visit(index, &mut |address| {
            if skip > 0 {
                skip -= 1;
            } else if out.len() < required {
                out.push(address);
            } else {
                return Err(ConflictInvariant);
            }
            Ok(())
        })?;
    }
    if out.len() != required {
        return Err(INVALID);
    }
    Ok(())
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    #[default]
    Missing,
    Complete,
    Invariant,
    Full,
}

impl From<ConflictInvariant> for Delivery {
    fn from(_: ConflictInvariant) -> Self {
        Self::Invariant
    }
}

#[derive(Default)]
pub(crate) struct TargetPart {
    targets: Vec<Address>,
    delivery: Delivery,
}

#[cfg(feature = "execution-evidence")]
impl TargetPart {
    pub(crate) fn retained_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.targets)
    }
}

/// false 只表示段内空间不足，可以在写共享表之前改用两遍收集。
fn single(
    pool: &ExecutionResources,
    source: &impl Source,
    total: usize,
    span: usize,
    parts: &mut [TargetPart],
    out: &mut Vec<Address>,
) -> Result<bool, StepError> {
    #[cfg(test)]
    let probe = PROBE.get();
    pool.for_each_part(parts, 1, |part, slot| {
        #[cfg(test)]
        if probe.drop_part == Some(part) {
            return;
        }
        let start = part * span;
        let output = &mut slot[0];
        let targets = &mut output.targets;
        targets.clear();
        for index in start..(start + span).min(total) {
            if let Err(error) = source.visit(index, &mut |address| {
                #[cfg(test)]
                if probe.full_part == Some(part) {
                    return Err(Delivery::Full);
                }
                if targets.len() == targets.capacity() {
                    targets.try_reserve(1).map_err(|_| Delivery::Full)?;
                }
                targets.push(address);
                Ok(())
            }) {
                output.delivery = error;
                return;
            }
        }
        output.delivery = Delivery::Complete;
    });
    // 每个交付只消费一次。即使有错也取走尾段状态，复用时无须再预清全表。
    let mut sum = 0usize;
    let mut retry = false;
    let mut stop = None;
    for (index, part) in parts.iter_mut().enumerate() {
        let state = std::mem::take(&mut part.delivery);
        if stop.is_some() {
            continue;
        }
        match state {
            Delivery::Complete => sum = sum.saturating_add(part.targets.len()),
            Delivery::Full => retry = true,
            Delivery::Invariant | Delivery::Missing => stop = Some(index * span),
        }
    }
    if let Some(end) = stop {
        if retry {
            for i in 0..end {
                source.visit(i, &mut |_| Ok::<_, ConflictInvariant>(()))?;
            }
        }
        return Err(INVALID);
    }
    if retry {
        return Ok(false);
    }
    prepare(out, sum)?;
    for part in parts {
        out.extend_from_slice(&part.targets);
    }
    Ok(true)
}

fn count_total(counts: &[Option<Result<usize, ConflictInvariant>>]) -> Result<usize, StepError> {
    let mut sum = 0_usize;
    for count in counts {
        sum = sum.saturating_add(count.ok_or(INVALID)??);
    }
    Ok(sum)
}

/// 首遍结果和填充票据都只在栈上存活。包含零项的段也必须交还自己的切片。
fn counted(
    pool: &ExecutionResources,
    source: &impl Source,
    total: usize,
    span: usize,
    out: &mut Vec<Address>,
) -> Result<(), StepError> {
    let parts = total.div_ceil(span);
    let mut counts = [None; TARGETS_MAX_PARTS];
    #[cfg(test)]
    let probe = PROBE.get();
    pool.for_each_part(&mut counts[..parts], 1, |part, slot| {
        #[cfg(test)]
        if probe.drop_count == Some(part) {
            return;
        }
        let start = part * span;
        let mut count = 0usize;
        let result = (start..(start + span).min(total)).try_for_each(|index| {
            source.visit(index, &mut |_| {
                count = count.saturating_add(1);
                Ok::<_, ConflictInvariant>(())
            })
        });
        slot[0] = Some(result.map(|()| count));
    });
    let sum = count_total(&counts[..parts])?;
    prepare(out, sum)?;
    out.resize(
        sum,
        Address::new(
            laneflow_static_contract::ConflictZoneOrdinal::from_raw(0),
            laneflow_static_contract::ParticipantStreamOrdinal::from_raw(0),
            0,
        ),
    );
    let mut rest = out.as_mut_slice();
    let mut work: [Option<&mut [Address]>; TARGETS_MAX_PARTS] = std::array::from_fn(|_| None);
    for (slot, count) in work.iter_mut().zip(&counts[..parts]) {
        let (head, tail) = rest.split_at_mut(count.ok_or(INVALID)??);
        *slot = Some(head);
        rest = tail;
    }
    pool.for_each_part(&mut work[..parts], 1, |part, slot| {
        #[cfg(test)]
        if probe.drop_fill == Some(part) {
            return;
        }
        let start = part * span;
        let Some(output) = slot[0].as_deref_mut() else {
            return;
        };
        let mut remaining = output.iter_mut();
        for index in start..(start + span).min(total) {
            let filled = source.visit(index, &mut |address| {
                *remaining.next().ok_or(ConflictInvariant)? = address;
                Ok::<_, ConflictInvariant>(())
            });
            if filled.is_err() {
                return;
            }
        }
        if remaining.len() == 0 {
            slot[0] = None;
        }
    });
    if work[..parts].iter().any(Option::is_some) {
        return Err(INVALID);
    }
    Ok(())
}
