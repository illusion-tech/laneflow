//! 每个分段独占与预览等长的空间，只交付连续命中前缀。
//! 已初始化范围跨拍复用，排序和决策只能看到本拍的有效切片。

use super::model::{WaitingDecisionOutcome, WaitingVehiclePlan};
use super::preview::{PREVIEW_MAX_PARTS, PREVIEW_PARALLEL_CONSUME_ROWS};
use super::{WaitingPlanError, reserve_waiting_exact};
use crate::kernel::execution::ExecutionResources;
use crate::{StepError, VehicleHandle};
use laneflow_static_contract::WaitingZoneOrdinal;
use std::ops::{Deref, DerefMut};

#[derive(Debug)]
pub(crate) struct WaitingPlans {
    storage: Vec<WaitingVehiclePlan>,
    used: usize,
}

impl Deref for WaitingPlans {
    type Target = [WaitingVehiclePlan];

    fn deref(&self) -> &Self::Target {
        &self.storage[..self.used]
    }
}

impl DerefMut for WaitingPlans {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.storage[..self.used]
    }
}

impl WaitingPlans {
    pub(crate) fn new(storage: Vec<WaitingVehiclePlan>) -> Self {
        Self { storage, used: 0 }
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.storage)
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.storage.capacity()
    }

    pub(super) fn clear(&mut self) {
        self.used = 0;
    }

    pub(super) fn reserve(&mut self, active: usize) -> Result<(), StepError> {
        let additional = active.saturating_sub(self.storage.len());
        reserve_waiting_exact(&mut self.storage, additional)
    }

    pub(super) fn collect(
        &mut self,
        previews: usize,
        execution: Option<&ExecutionResources>,
        plan: impl Fn(usize) -> Result<Option<WaitingVehiclePlan>, WaitingPlanError> + Sync,
    ) -> Result<(), WaitingPlanError> {
        debug_assert!(previews <= self.storage.capacity());
        debug_assert_eq!(self.used, 0);
        if previews >= PREVIEW_PARALLEL_CONSUME_ROWS
            && let Some(resources) = execution.filter(|pool| pool.coordinator_parallel())
        {
            return self.collect_parallel(previews, resources, plan);
        }

        for index in 0..previews {
            if let Some(hit) = plan(index)? {
                if self.used < self.storage.len() {
                    self.storage[self.used] = hit;
                } else {
                    self.storage.push(hit);
                }
                self.used += 1;
            }
        }
        Ok(())
    }

    fn collect_parallel(
        &mut self,
        previews: usize,
        resources: &ExecutionResources,
        plan: impl Fn(usize) -> Result<Option<WaitingVehiclePlan>, WaitingPlanError> + Sync,
    ) -> Result<(), WaitingPlanError> {
        // 每份预览至多命中一次，帧前预留已覆盖全部输出，不再需要可选命中表或续算。
        if self.storage.len() < previews {
            self.storage.resize(previews, empty_slot());
        }
        let wanted = (resources.dispatch_threads() * 4).min(PREVIEW_MAX_PARTS);
        let span = previews.div_ceil(wanted);
        let parts = previews.div_ceil(span);
        let mut stats = [(0usize, None); PREVIEW_MAX_PARTS];
        {
            let mut chunks = self.storage[..previews].chunks_mut(span).zip(&mut stats);
            let mut work: [_; PREVIEW_MAX_PARTS] = std::array::from_fn(|_| chunks.next());
            resources.for_each_part(&mut work[..parts], 1, |part, slice| {
                let (rows, (count, error)) = slice[0].as_mut().expect("assigned preview slice");
                let start = part * span;
                for index in start..start + rows.len() {
                    match plan(index) {
                        Ok(Some(hit)) => {
                            rows[*count] = hit;
                            *count += 1;
                        }
                        Ok(None) => {}
                        Err(reason) => {
                            *error = Some(reason);
                            break;
                        }
                    }
                }
            });
        }

        // 前段命中数不大于其输入数，左移只可能与当前段重叠，不会覆盖下一段。
        for (part, &(count, error)) in stats[..parts].iter().enumerate() {
            let start = part * span;
            if count != 0 && start != self.used {
                self.storage.copy_within(start..start + count, self.used);
            }
            self.used += count;
            if let Some(error) = error {
                return Err(error);
            }
        }
        Ok(())
    }
}

fn empty_slot() -> WaitingVehiclePlan {
    WaitingVehiclePlan {
        vehicle: VehicleHandle::new(0, 0),
        vehicle_update_sequence: 0,
        occurrence_index: 0,
        zone: WaitingZoneOrdinal::from_raw(0),
        maneuver_index: 0,
        entry_hop: 0,
        release_hop: 0,
        approach_distance_mm: 0,
        preview_route_edge_index: 0,
        decision: WaitingDecisionOutcome::NotEvaluated,
        stop_hop: None,
        stop_zone: None,
        stop_maneuver_index: None,
        projection: None,
        admission_sequence: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::execution::{RESOURCE_TEST_LOCK, WorldExecution};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn plans_are_evaluated_once_and_compacted_in_preview_order() {
        let _lock = RESOURCE_TEST_LOCK.lock().unwrap();
        let world = crate::kernel::waiting::tests::multi_gate_world(1);
        let pool = WorldExecution::start_private(
            crate::ExecutionConfig::new(std::num::NonZeroU32::new(4).unwrap()),
            &world.state,
        );
        let mut plans = WaitingPlans::new(Vec::new());
        plans.reserve(4_103).unwrap();
        let capacity = plans.capacity();
        for execution in [Some(pool.resources()), None] {
            for (n, stride) in [
                (4_103, 1),
                (4_097, 2),
                (4_096, 257),
                (4_095, 1),
                (33, 0),
                (0, 0),
            ] {
                plans.clear();
                let calls = (0..n).map(|_| AtomicUsize::new(0)).collect::<Vec<_>>();
                let hit = |i: usize| stride != 0 && i.is_multiple_of(stride);
                plans
                    .collect(n, execution, |i| {
                        calls[i].fetch_add(1, Ordering::Relaxed);
                        Ok(hit(i).then(|| WaitingVehiclePlan {
                            vehicle_update_sequence: u32::try_from(2 * i + 1).unwrap(),
                            ..empty_slot()
                        }))
                    })
                    .unwrap();
                assert!(calls.iter().all(|v| v.load(Ordering::Relaxed) == 1));
                assert!(
                    plans
                        .iter()
                        .map(|p| p.vehicle_update_sequence as usize)
                        .eq((0..n).filter(|&i| hit(i)).map(|i| 2 * i + 1))
                );
                assert_eq!(plans.capacity(), capacity);
                assert_eq!(plans.storage.len(), 4_103);
            }
            plans.clear();
            let err = plans
                .collect(4_103, execution, |i| match i {
                    3 => Err(WaitingPlanError::Conflict),
                    4_000 => Err(WaitingPlanError::Waiting),
                    _ => Ok(Some(empty_slot())),
                })
                .unwrap_err();
            assert_eq!(err, WaitingPlanError::Conflict);
            assert_eq!(plans.len(), 3);
        }
    }
}
